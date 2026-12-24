// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
use bimv_core::{
    ActionId, Change, CommitRequest, ContentId, DomainId, ElementId, MaintenanceLimits, NodeId,
    ProjectId, Repository, SessionId, TransactionId, UserId,
    identity::{
        action::{ActionBody, Operation, SigningIntent, sign_action},
        crypto::{MemorySigner, Signer},
        dossier::PresentedPolicyDecision,
        policy::{ControlChange, Permission, PolicyState, Subject, TrustAnchor},
    },
};
use redb::ReadableDatabase;

fn fixture() -> (
    tempfile::TempDir,
    Repository,
    TrustAnchor,
    MemorySigner,
    MemorySigner,
    PolicyState,
) {
    let temp = tempfile::tempdir().unwrap();
    let project = ProjectId::from_bytes([1; 16]);
    let repo = Repository::create(temp.path().join("source"), project).unwrap();
    let mut root = MemorySigner::from_seed([2; 32]);
    let user = MemorySigner::from_seed([3; 32]);
    let anchor = TrustAnchor::new(project, DomainId::from_bytes([4; 16]), root.public_key());
    repo.enable_authority_journal().unwrap();
    repo.register_authority(anchor.clone()).unwrap();
    let mut policy = PolicyState::new(anchor.clone());
    let record = policy.prepare_control(
        ControlChange::Enroll {
            subject: Subject::User(UserId::from_bytes([5; 16])),
            public_key: user.public_key(),
            permissions: vec![Permission::Comment],
        },
        root.public_key().credential_id(),
    );
    let confirmation = record.digest().unwrap();
    let signed = bimv_core::identity::policy::SignedControlRecord::sign_record(
        record,
        &mut root,
        confirmation,
    )
    .unwrap();
    repo.append_control(&anchor, policy.head(), signed.clone())
        .unwrap();
    policy.apply(signed).unwrap();
    (temp, repo, anchor, root, user, policy)
}
fn action(
    anchor: &TrustAnchor,
    user: &mut MemorySigner,
    policy: &PolicyState,
    id: u8,
) -> bimv_core::identity::action::SignedAction {
    sign_action(
        ActionBody {
            version: 1,
            profile: 1,
            project: anchor.project(),
            domain: anchor.domain(),
            id: ActionId::from_bytes([id; 16]),
            actor: Subject::User(UserId::from_bytes([5; 16])),
            credential: user.public_key().credential_id(),
            node: NodeId::from_bytes([6; 16]),
            session: SessionId::from_bytes([7; 16]),
            policy: policy.head(),
            claimed_timestamp: None,
            sources: vec![],
            operation: Operation::Comment {
                content_root: ContentId::hash(b"comment"),
                anchor_root: ContentId::hash(b"anchor"),
            },
        },
        user,
        SigningIntent::Routine,
    )
    .unwrap()
}
fn draft(repo: &Repository) -> (CommitRequest, ContentId) {
    let request = CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([1; 16]),
        expected_head: None,
        message: "Original unattributed draft".into(),
        changes: vec![Change {
            element: ElementId::from_bytes([1; 16]),
            expected: None,
            value: Some(b"model".to_vec()),
        }],
    };
    let revision = repo.commit(&request).unwrap().revision;
    (request, revision)
}
fn revoke(
    repo: &Repository,
    anchor: &TrustAnchor,
    policy: &mut PolicyState,
    root: &mut MemorySigner,
    user: &MemorySigner,
) {
    let change = ControlChange::Revoke {
        credential: user.public_key().credential_id(),
    };
    let confirmation = policy
        .prepare_control(change.clone(), root.public_key().credential_id())
        .digest()
        .unwrap();
    let signed = policy.create_control(change, root, confirmation).unwrap();
    repo.append_control(anchor, policy.head(), signed.clone())
        .unwrap();
    policy.apply(signed).unwrap();
}

#[test]
fn independent_v2_restore_preserves_drafts_controls_and_revoked_proposals() {
    let (temp, repo, anchor, mut root, mut user, mut policy) = fixture();
    let (request, revision) = draft(&repo);
    let proposal = action(&anchor, &mut user, &policy, 10);
    let first = repo.retain_action(&anchor, proposal.clone()).unwrap();
    revoke(&repo, &anchor, &mut policy, &mut root, &user);
    let second = action(
        &anchor,
        &mut user,
        &{
            // Deliberately reuse the retained signing checkpoint.
            let mut old = PolicyState::new(anchor.clone());
            old.apply(policy.records()[0].clone()).unwrap();
            old
        },
        11,
    );
    let denied = repo.retain_action(&anchor, second.clone()).unwrap();
    assert!(matches!(
        denied.presented_policy_decision,
        PresentedPolicyDecision::Denied { .. }
    ));
    let file = temp.path().join("snapshot.backup");
    let original = repo
        .export_backup(&file, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(original.verification.authorities, 1);
    assert_eq!(original.verification.authority_controls, 2);
    assert_eq!(original.verification.retained_actions, 2);
    assert_eq!(&std::fs::read(&file).unwrap()[..8], b"BVBACK\x02\0");
    drop(repo);
    std::fs::remove_dir_all(temp.path().join("source")).unwrap();
    let (restored, _) = Repository::restore_backup(
        &file,
        temp.path().join("restored"),
        Some(original.snapshot),
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(restored.head("main").unwrap(), Some(revision));
    assert_eq!(
        restored.commit(&request).unwrap().attribution,
        "unattributed-draft"
    );
    let retry = restored.retain_action(&anchor, proposal).unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.retained_policy, first.retained_policy);
    assert!(matches!(
        retry.presented_policy_decision,
        PresentedPolicyDecision::Denied { .. }
    ));
    assert_eq!(
        restored
            .retained_action(anchor.domain(), second.body.id)
            .unwrap()
            .action,
        second
    );
    let mut reexport = Vec::new();
    restored
        .write_backup(&mut reexport, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(reexport, std::fs::read(file).unwrap());
}

#[test]
fn explicit_upgrade_preserves_v1_identity_and_v1_backups_remain_restorable() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("source");
    let repo = Repository::create(&path, ProjectId::from_bytes([9; 16])).unwrap();
    let (request, revision) = draft(&repo);
    let v1 = temp.path().join("old.backup");
    repo.export_backup(&v1, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(&std::fs::read(&v1).unwrap()[..8], b"BVBACK\x01\0");
    repo.enable_authority_journal().unwrap();
    repo.enable_authority_journal().unwrap();
    assert_eq!(repo.commit(&request).unwrap().revision, revision);
    assert_eq!(
        repo.verify(MaintenanceLimits::default())
            .unwrap()
            .retained_actions,
        0
    );
    drop(repo);
    let db = redb::Database::open(path.join("repository.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    let meta = tx
        .open_table(redb::TableDefinition::<&str, &[u8]>::new("metadata"))
        .unwrap();
    // The old binary accepts exactly this v1 marker; upgraded repositories must fail that gate.
    assert_ne!(
        meta.get("format").unwrap().unwrap().value(),
        b"bimv-local-draft-v1"
    );
    drop(meta);
    drop(tx);
    drop(db);
    let (old, _) = Repository::restore_backup(
        v1,
        temp.path().join("old-restored"),
        None,
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(old.commit(&request).unwrap().revision, revision);
}

fn action_value_range(bytes: &[u8]) -> std::ops::Range<usize> {
    fn u64at(bytes: &[u8], pos: &mut usize) -> usize {
        let n = u64::from_be_bytes(bytes[*pos..*pos + 8].try_into().unwrap()) as usize;
        *pos += 8;
        n
    }
    let mut cursor = 24;
    let objects = u64at(bytes, &mut cursor);
    let branches = u64at(bytes, &mut cursor);
    let transactions = u64at(bytes, &mut cursor);
    let anchors = u64at(bytes, &mut cursor);
    let controls = u64at(bytes, &mut cursor);
    let actions = u64at(bytes, &mut cursor);
    assert_eq!(actions, 1);
    for _ in 0..objects {
        cursor += 32;
        let len = u64at(bytes, &mut cursor);
        cursor += len;
    }
    for _ in 0..branches {
        let len = u64at(bytes, &mut cursor);
        cursor += len;
        let tag = bytes[cursor];
        cursor += 1;
        if tag == 1 {
            cursor += 32;
        }
    }
    cursor += 80 * transactions;
    for _ in 0..anchors + controls {
        let len = u64at(bytes, &mut cursor);
        cursor += len;
        let len = u64at(bytes, &mut cursor);
        cursor += len;
    }
    let len = u64at(bytes, &mut cursor);
    cursor += len;
    let len = u64at(bytes, &mut cursor);
    cursor..cursor + len
}

#[test]
fn recomputed_backup_checksum_cannot_hide_missing_authority_checkpoint() {
    let (temp, repo, anchor, _, mut user, policy) = fixture();
    repo.retain_action(&anchor, action(&anchor, &mut user, &policy, 10))
        .unwrap();
    let mut bytes = Vec::new();
    repo.write_backup(&mut bytes, MaintenanceLimits::default())
        .unwrap();
    let range = action_value_range(&bytes);
    let mut value: serde_json::Value = serde_json::from_slice(&bytes[range.clone()]).unwrap();
    value["retained_policy"] = serde_json::json!(ContentId::hash(b"missing"));
    // Preserve the canonical field order by decoding through the public schema.
    let forged: bimv_core::RetainedAction = serde_json::from_value(value).unwrap();
    let encoded = serde_json::to_vec(&forged).unwrap();
    assert_eq!(encoded.len(), range.len());
    bytes[range].copy_from_slice(&encoded);
    let body = bytes.len() - 32;
    let digest = ContentId::hash(&bytes[..body]);
    bytes[body..].copy_from_slice(digest.as_bytes());
    let file = temp.path().join("forged.backup");
    std::fs::write(&file, bytes).unwrap();
    let destination = temp.path().join("must-not-exist");
    assert!(
        Repository::restore_backup(file, &destination, None, MaintenanceLimits::default()).is_err()
    );
    assert!(!destination.exists());
    assert_eq!(
        repo.verify(MaintenanceLimits::default())
            .unwrap()
            .retained_actions,
        1
    );
}

#[test]
fn combined_native_and_journal_quotas_apply_before_restore_publication() {
    let (temp, repo, anchor, _, mut user, policy) = fixture();
    draft(&repo);
    repo.retain_action(&anchor, action(&anchor, &mut user, &policy, 10))
        .unwrap();
    let file = temp.path().join("valid.backup");
    repo.export_backup(&file, MaintenanceLimits::default())
        .unwrap();
    let limits = MaintenanceLimits {
        max_transactions: 1,
        ..MaintenanceLimits::default()
    };
    assert!(repo.verify(limits).is_err());
    let destination = temp.path().join("over-budget");
    assert!(Repository::restore_backup(file, &destination, None, limits).is_err());
    assert!(!destination.exists());
}

#[test]
fn open_refuses_to_recreate_a_missing_authoritative_table() {
    let (temp, repo, _, _, _, _) = fixture();
    drop(repo);
    let path = temp.path().join("source");
    let db = redb::Database::open(path.join("repository.redb")).unwrap();
    let tx = db.begin_write().unwrap();
    assert!(
        tx.delete_table(redb::TableDefinition::<&[u8], &[u8]>::new(
            "authority_controls"
        ))
        .unwrap()
    );
    tx.commit().unwrap();
    drop(db);
    assert!(Repository::open(path).is_err());
}

#[test]
fn authority_update_during_backup_does_not_change_its_pinned_history() {
    struct DuringWrite<F: FnOnce()> {
        bytes: Vec<u8>,
        callback: Option<F>,
    }
    impl<F: FnOnce()> std::io::Write for DuringWrite<F> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if let Some(callback) = self.callback.take() {
                callback();
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (temp, repo, anchor, mut root, mut user, mut policy) = fixture();
    repo.retain_action(&anchor, action(&anchor, &mut user, &policy, 10))
        .unwrap();
    let mut output = DuringWrite {
        bytes: vec![],
        callback: Some(|| revoke(&repo, &anchor, &mut policy, &mut root, &user)),
    };
    let backup = repo
        .write_backup(&mut output, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(backup.verification.authority_controls, 1);
    let bytes = output.bytes;
    assert_eq!(
        repo.verify(MaintenanceLimits::default())
            .unwrap()
            .authority_controls,
        2
    );
    let file = temp.path().join("pinned.backup");
    std::fs::write(&file, bytes).unwrap();
    let (restored, report) = Repository::restore_backup(
        file,
        temp.path().join("pinned"),
        Some(backup.snapshot),
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(report.verification.authority_controls, 1);
    assert_eq!(
        restored
            .verify(MaintenanceLimits::default())
            .unwrap()
            .retained_actions,
        1
    );
}
