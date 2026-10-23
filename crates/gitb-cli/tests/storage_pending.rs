// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Isolated prepared-witness fixtures for CLI recovery qualification.
//! These are constructed crash images, not evidence of real process failures;
//! core subprocess tests separately exercise abrupt durability boundaries.
mod common;
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, ProjectId, Repository, TransactionId,
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

struct PreparedFixture {
    _directory: tempfile::TempDir,
    source: PathBuf,
    proposed_revision: ContentId,
}
impl PreparedFixture {
    fn new(native_proposed: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let source = directory.path().join("source");
        drop(Repository::create(&source, ProjectId::from_bytes([101; 16])).unwrap());
        let prior_native = fs::read(source.join("repository.redb")).unwrap();
        let repository = Repository::open(&source).unwrap();
        let proposed_revision = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([102; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([103; 16]),
                    expected: None,
                    value: Some(b"prepared candidate".to_vec()),
                }],
                message: "A prepared CLI recovery fixture".into(),
            })
            .unwrap()
            .revision;
        drop(repository);
        mark_prepared(
            &source,
            if native_proposed {
                None
            } else {
                Some(&prior_native)
            },
        );
        Self {
            _directory: directory,
            source,
            proposed_revision,
        }
    }
    fn ancestor() -> Self {
        let directory = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let source = directory.path().join("source");
        drop(Repository::create(&source, ProjectId::from_bytes([101; 16])).unwrap());
        let ancestor_native = fs::read(source.join("repository.redb")).unwrap();
        let repository = Repository::open(&source).unwrap();
        let element = ElementId::from_bytes([103; 16]);
        let prior = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([102; 16]),
                expected_head: None,
                changes: vec![Change {
                    element,
                    expected: None,
                    value: Some(b"prior value".to_vec()),
                }],
                message: "Prior retained model".into(),
            })
            .unwrap()
            .revision;
        let proposed_revision = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([104; 16]),
                expected_head: Some(prior),
                changes: vec![Change {
                    element,
                    expected: Some(Repository::blob_id(b"prior value")),
                    value: Some(b"prepared candidate".to_vec()),
                }],
                message: "Proposed retained model".into(),
            })
            .unwrap()
            .revision;
        drop(repository);
        mark_prepared(&source, Some(&ancestor_native));
        Self {
            _directory: directory,
            source,
            proposed_revision,
        }
    }
}
fn mark_prepared(source: &Path, prior_native: Option<&[u8]>) {
    let floor_id = Repository::storage_status(source).unwrap().floor.unwrap();
    let floors = source.join(".gitb-storage/floors");
    let next_bytes = fs::read_to_string(floors.join(format!("{floor_id}.json"))).unwrap();
    let next: Value = serde_json::from_str(&next_bytes).unwrap();
    let prior_id = next["previous"].as_str().unwrap();
    let prior_bytes = fs::read_to_string(floors.join(format!("{prior_id}.json"))).unwrap();
    // Reuse actual canonical floor preimages and deliberately construct only
    // the public version-1 prepared envelope in this isolated test fixture.
    let witness =
        format!("{{\"state\":\"prepared\",\"prior\":{prior_bytes},\"next\":{next_bytes}}}");
    let body = format!("{{\"version\":1,\"witness\":{witness}}}");
    let mut checksum = b"gitb/storage-witness/v1\0".to_vec();
    checksum.extend_from_slice(body.as_bytes());
    let checksum = ContentId::hash(&checksum);
    let envelope = format!("{{\"version\":1,\"witness\":{witness},\"checksum\":\"{checksum}\"}}");
    fs::write(source.join(".gitb-storage/witness.json"), envelope).unwrap();
    if let Some(prior_native) = prior_native {
        fs::write(source.join("repository.redb"), prior_native).unwrap();
    }
}

fn call(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_gitb"))
        .args(args)
        .output()
        .unwrap()
}
fn success(output: std::process::Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"].clone()
}
fn failure(output: std::process::Output) -> Value {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    serde_json::from_slice(&output.stderr).unwrap()
}
fn inspect(fixture: &PreparedFixture) -> Value {
    success(call(&[
        "storage",
        "inspect-pending",
        fixture.source.to_str().unwrap(),
    ]))
}
fn store(fixture: &PreparedFixture) -> PathBuf {
    let store = fixture._directory.path().join("account-trust");
    common::pin(&store, &[]);
    store
}

fn account_state(path: &Path) -> (Vec<u8>, Value) {
    let store = gitb_trust::TrustStore::open_existing(path).unwrap();
    let state = serde_json::to_value(store.status().unwrap()).unwrap();
    (fs::read(path.join("head-witness.json")).unwrap(), state)
}

fn evidence(path: &Path) -> BTreeMap<PathBuf, ContentId> {
    fn collect(root: &Path, path: &Path, output: &mut BTreeMap<PathBuf, ContentId>) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                collect(root, &entry.path(), output);
            } else {
                output.insert(
                    entry.path().strip_prefix(root).unwrap().to_path_buf(),
                    ContentId::hash(&fs::read(entry.path()).unwrap()),
                );
            }
        }
    }
    let mut output = BTreeMap::new();
    collect(path, path, &mut output);
    output
}
#[test]
fn valid_prepared_prior_and_proposed_images_remain_read_only_quarantined() {
    for native_proposed in [false, true] {
        let fixture = PreparedFixture::new(native_proposed);
        let before = evidence(&fixture.source);
        let output = Command::new(env!("CARGO_BIN_EXE_gitb"))
            .args(["storage", "status", fixture.source.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output: Value = serde_json::from_slice(&output.stdout).unwrap();
        let status = &output["result"]["storage"];
        assert_eq!(status["state"], "quarantined");
        assert!(
            status["reason"]
                .as_str()
                .unwrap()
                .contains("prepared storage")
        );
        let ordinary = Command::new(env!("CARGO_BIN_EXE_gitb"))
            .args(["head", fixture.source.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(!ordinary.status.success());
        let ordinary: Value = serde_json::from_slice(&ordinary.stderr).unwrap();
        assert_eq!(ordinary["code"], "storage_quarantined");
        assert_eq!(evidence(&fixture.source), before);
    }
}

#[test]
fn pending_inspection_and_exact_confirmed_recovery_handle_both_native_states() {
    for native_proposed in [false, true] {
        let fixture = PreparedFixture::new(native_proposed);
        let account = store(&fixture);
        let before = evidence(&fixture.source);
        let inspected = inspect(&fixture);
        let context = &inspected["prepared_recovery"];
        assert_eq!(
            context["actual"],
            if native_proposed { "proposed" } else { "prior" }
        );
        assert_eq!(inspected["source_read_only"], true);
        assert!(context.get("records").is_none());
        let confirmation = context["confirmation"].as_str().unwrap();
        let destination = fixture._directory.path().join("recovered");
        let recovered = success(call(&[
            "storage",
            "recover-pending",
            fixture.source.to_str().unwrap(),
            destination.to_str().unwrap(),
            "--trust-store",
            account.to_str().unwrap(),
            "--confirm",
            confirmation,
        ]));
        assert_eq!(recovered["original_unchanged"], true);
        assert_eq!(recovered["shared_admission"], false);
        assert_eq!(recovered["independent_policy_verified"], true);
        assert!(recovered["policy_operation"].is_null());
        assert_eq!(
            recovered["recovery"]["source"]["confirmation"],
            confirmation
        );
        let repository = Repository::open(&destination).unwrap();
        assert_eq!(
            repository.head("main").unwrap(),
            Some(fixture.proposed_revision)
        );
        assert_eq!(
            repository
                .value(fixture.proposed_revision, ElementId::from_bytes([103; 16]))
                .unwrap(),
            Some(b"prepared candidate".to_vec())
        );
        assert_eq!(evidence(&fixture.source), before);
        assert_eq!(
            Repository::storage_status(&fixture.source).unwrap().state,
            "quarantined"
        );
    }
}

#[test]
fn pending_recovery_requires_exact_confirmation_and_an_existing_separate_store() {
    let fixture = PreparedFixture::new(false);
    let account = store(&fixture);
    let source_before = evidence(&fixture.source);
    let account_before = account_state(&account);
    let destination = fixture._directory.path().join("must-not-exist");
    let wrong = ContentId::from_bytes([0; 32]).to_string();
    let denied = failure(call(&[
        "storage",
        "recover-pending",
        fixture.source.to_str().unwrap(),
        destination.to_str().unwrap(),
        "--trust-store",
        account.to_str().unwrap(),
        "--confirm",
        &wrong,
    ]));
    assert!(denied["error"].as_str().unwrap().contains("confirmation"));
    assert!(!destination.exists());
    assert_eq!(account_state(&account), account_before);
    let context = inspect(&fixture);
    let confirm = context["prepared_recovery"]["confirmation"]
        .as_str()
        .unwrap();
    let missing = fixture._directory.path().join("missing-account");
    failure(call(&[
        "storage",
        "recover-pending",
        fixture.source.to_str().unwrap(),
        destination.to_str().unwrap(),
        "--trust-store",
        missing.to_str().unwrap(),
        "--confirm",
        confirm,
    ]));
    assert!(!missing.exists());
    assert!(!destination.exists());
    let destination_inside_store = account.join("model");
    let denied = failure(call(&[
        "storage",
        "recover-pending",
        fixture.source.to_str().unwrap(),
        destination_inside_store.to_str().unwrap(),
        "--trust-store",
        account.to_str().unwrap(),
        "--confirm",
        confirm,
    ]));
    assert!(denied["error"].as_str().unwrap().contains("separate"));
    assert!(!destination_inside_store.exists());
    assert_eq!(evidence(&fixture.source), source_before);
    assert_eq!(account_state(&account), account_before);
}

#[test]
fn pending_recovery_limits_and_destination_guard_fail_without_source_mutation() {
    let fixture = PreparedFixture::new(true);
    let account = store(&fixture);
    let before = evidence(&fixture.source);
    let denied = failure(call(&[
        "storage",
        "inspect-pending",
        fixture.source.to_str().unwrap(),
        "--max-database-bytes",
        "1",
    ]));
    assert!(denied["error"].as_str().unwrap().contains("bytes"));
    let denied = failure(call(&[
        "storage",
        "inspect-pending",
        fixture.source.to_str().unwrap(),
        "--max-floors",
        "1",
    ]));
    assert!(denied["error"].as_str().unwrap().contains("work"));
    let destination = fixture._directory.path().join("occupied");
    fs::create_dir(&destination).unwrap();
    fs::write(destination.join("keep"), b"unchanged destination").unwrap();
    let context = inspect(&fixture);
    let confirm = context["prepared_recovery"]["confirmation"]
        .as_str()
        .unwrap();
    let denied = failure(call(&[
        "storage",
        "recover-pending",
        fixture.source.to_str().unwrap(),
        destination.to_str().unwrap(),
        "--trust-store",
        account.to_str().unwrap(),
        "--confirm",
        confirm,
    ]));
    assert!(denied["error"].as_str().unwrap().contains("exists"));
    assert_eq!(
        fs::read(destination.join("keep")).unwrap(),
        b"unchanged destination"
    );
    assert_eq!(evidence(&fixture.source), before);
}

use gitb_core::{
    DomainId, UserId,
    identity::{
        crypto::{MemorySigner, Signer},
        policy::{
            ControlChange, Permission, PolicyState, SignedControlRecord, Subject, TrustAnchor,
        },
    },
};

struct PolicyFixture {
    directory: tempfile::TempDir,
    source: PathBuf,
    anchor: TrustAnchor,
    root: MemorySigner,
    prior: PolicyState,
    proposed: PolicyState,
    record: SignedControlRecord,
}
fn sign_control(
    policy: &PolicyState,
    root: &mut MemorySigner,
    change: ControlChange,
) -> SignedControlRecord {
    let record = policy.prepare_control(change, root.public_key().credential_id());
    let confirmation = record.digest().unwrap();
    SignedControlRecord::sign_record(record, root, confirmation).unwrap()
}
fn enrollment(seed: u8) -> ControlChange {
    ControlChange::Enroll {
        subject: Subject::User(UserId::from_bytes([seed; 16])),
        public_key: MemorySigner::from_seed([seed; 32]).public_key(),
        permissions: vec![Permission::Comment],
    }
}
impl PolicyFixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        let project = ProjectId::from_bytes([110; 16]);
        let repository = Repository::create(&source, project).unwrap();
        repository.enable_authority_journal().unwrap();
        let mut root = MemorySigner::from_seed([111; 32]);
        let anchor = TrustAnchor::new(project, DomainId::from_bytes([112; 16]), root.public_key());
        repository.register_authority(anchor.clone()).unwrap();
        let mut prior = PolicyState::new(anchor.clone());
        let first = sign_control(&prior, &mut root, enrollment(113));
        repository
            .append_control(&anchor, prior.head(), first.clone())
            .unwrap();
        prior.apply(first).unwrap();
        let record = sign_control(&prior, &mut root, enrollment(114));
        let mut proposed = prior.clone();
        repository
            .append_control(&anchor, prior.head(), record.clone())
            .unwrap();
        proposed.apply(record.clone()).unwrap();
        drop(repository);
        mark_prepared(&source, None);
        Self {
            directory,
            source,
            anchor,
            root,
            prior,
            proposed,
            record,
        }
    }
    fn account(&self, enrolled: bool) -> (PathBuf, gitb_trust::TrustStore) {
        let path = self.directory.path().join("account-trust");
        common::pin(
            &path,
            if enrolled {
                std::slice::from_ref(&self.anchor)
            } else {
                &[]
            },
        );
        let store = gitb_trust::TrustStore::open_existing(&path).unwrap();
        (path, store)
    }
    fn recover(&self, account: &Path, destination: &Path) -> std::process::Output {
        let inspected = success(call(&[
            "storage",
            "inspect-pending",
            self.source.to_str().unwrap(),
        ]));
        let confirm = inspected["prepared_recovery"]["confirmation"]
            .as_str()
            .unwrap();
        call(&[
            "storage",
            "recover-pending",
            self.source.to_str().unwrap(),
            destination.to_str().unwrap(),
            "--trust-store",
            account.to_str().unwrap(),
            "--confirm",
            confirm,
        ])
    }
    fn stage(
        &self,
        store: &gitb_trust::TrustStore,
        record: SignedControlRecord,
    ) -> gitb_trust::PendingIntent {
        let guard = store.guard().unwrap();
        let pin = guard
            .pin(self.anchor.project(), self.anchor.domain())
            .unwrap();
        let observed = pin.advance_verified_policy(&self.prior).unwrap();
        let mut projected = self.prior.clone();
        projected.apply(record.clone()).unwrap();
        let advance = observed.next().advance_verified_policy(&projected).unwrap();
        guard
            .stage(
                gitb_trust::PendingPolicyOperation::AppendControl {
                    anchor: self.anchor.clone(),
                    remembered: Some(self.prior.head()),
                    expected_policy: self.prior.head(),
                    record,
                },
                &[observed],
                &[advance],
            )
            .unwrap()
    }
}

#[test]
fn pending_policy_recovery_requires_independent_root_and_preserves_known_revocation() {
    let mut fixture = PolicyFixture::new();
    let (account, store) = fixture.account(false);
    let before = evidence(&fixture.source);
    let destination = fixture.directory.path().join("never-published");
    let denied = failure(fixture.recover(&account, &destination));
    assert!(
        denied["error"]
            .as_str()
            .unwrap()
            .contains("independently enrolled")
    );
    assert!(!destination.exists());
    let enrollment = gitb_core::identity::trust::TrustEnrollment {
        profile: gitb_core::identity::trust::TRUST_PROFILE,
        project: fixture.anchor.project(),
        domain: fixture.anchor.domain(),
        root: *fixture.anchor.root(),
    };
    let pin = store
        .bootstrap(
            &enrollment,
            enrollment.fingerprint(),
            enrollment.digest().unwrap(),
        )
        .unwrap();
    let mut revoked = fixture.prior.clone();
    let record = sign_control(
        &revoked,
        &mut fixture.root,
        ControlChange::Revoke {
            credential: MemorySigner::from_seed([113; 32])
                .public_key()
                .credential_id(),
        },
    );
    revoked.apply(record).unwrap();
    store
        .advance(&pin.advance_verified_policy(&revoked).unwrap())
        .unwrap();
    let denied = failure(fixture.recover(&account, &destination));
    assert_eq!(denied["coordination"]["repository_write"], "not_attempted");
    assert_eq!(
        store
            .pin(fixture.anchor.project(), fixture.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        revoked.head()
    );
    assert!(!destination.exists());
    assert_eq!(evidence(&fixture.source), before);
}

#[test]
fn pending_policy_recovery_finalizes_only_the_exact_already_retained_host_operation() {
    let fixture = PolicyFixture::new();
    let (account, store) = fixture.account(true);
    let pending = fixture.stage(&store, fixture.record.clone());
    let before = evidence(&fixture.source);
    let destination = fixture.directory.path().join("recovered");
    let receipt = success(fixture.recover(&account, &destination));
    assert_eq!(receipt["policy_operation"]["id"], pending.id.to_string());
    assert!(store.pending(fixture.anchor.project()).unwrap().is_none());
    assert_eq!(
        store
            .pin(fixture.anchor.project(), fixture.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        fixture.proposed.head()
    );
    assert_eq!(store.receipt(pending.id).unwrap().unwrap().id, pending.id);
    let recovered = Repository::open(&destination).unwrap();
    assert_eq!(
        recovered
            .authority_policy_snapshot(&fixture.anchor, None)
            .unwrap()
            .head(),
        fixture.proposed.head()
    );
    assert_eq!(evidence(&fixture.source), before);
}

#[test]
fn a_different_host_pending_operation_is_retained_while_valid_candidate_policy_is_learned() {
    let mut fixture = PolicyFixture::new();
    let (account, store) = fixture.account(true);
    let different = sign_control(&fixture.prior, &mut fixture.root, enrollment(115));
    let pending = fixture.stage(&store, different);
    let before = evidence(&fixture.source);
    let destination = fixture.directory.path().join("never-published");
    let denied = failure(fixture.recover(&account, &destination));
    assert_eq!(denied["coordination"]["repository_write"], "not_attempted");
    assert_eq!(denied["coordination"]["pending_recovery"], true);
    assert_eq!(
        store.pending(fixture.anchor.project()).unwrap().unwrap().id,
        pending.id
    );
    assert_eq!(
        store
            .recovery_pin(fixture.anchor.project(), fixture.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        fixture.proposed.head()
    );
    assert!(!destination.exists());
    assert_eq!(evidence(&fixture.source), before);
}

#[test]
fn older_native_ancestor_requires_verified_suffix_and_preserves_original_source() {
    let fixture = PreparedFixture::ancestor();
    let account = store(&fixture);
    let before = evidence(&fixture.source);
    let inspected = inspect(&fixture);
    let context = &inspected["prepared_recovery"];
    assert_eq!(context["actual"], "ancestor");
    assert!(context["actual_snapshot"].as_str().is_some());
    assert_ne!(context["actual_snapshot"], context["prior_snapshot"]);
    assert_ne!(context["actual_snapshot"], context["proposed_snapshot"]);
    let limited = failure(call(&[
        "storage",
        "inspect-pending",
        fixture.source.to_str().unwrap(),
        "--max-floors",
        "3",
    ]));
    assert!(limited["error"].as_str().unwrap().contains("limit"));
    let confirm = context["confirmation"].as_str().unwrap();
    let destination = fixture._directory.path().join("recovered");
    let receipt = success(call(&[
        "storage",
        "recover-pending",
        fixture.source.to_str().unwrap(),
        destination.to_str().unwrap(),
        "--trust-store",
        account.to_str().unwrap(),
        "--confirm",
        confirm,
    ]));
    assert_eq!(receipt["recovery"]["source"]["actual"], "ancestor");
    let recovered = Repository::open(&destination).unwrap();
    assert_eq!(
        recovered.head("main").unwrap(),
        Some(fixture.proposed_revision)
    );
    let prior = recovered
        .revision(fixture.proposed_revision)
        .unwrap()
        .parent
        .unwrap();
    let element = ElementId::from_bytes([103; 16]);
    assert_eq!(
        recovered.value(prior, element).unwrap(),
        Some(b"prior value".to_vec())
    );
    assert_eq!(
        recovered.value(fixture.proposed_revision, element).unwrap(),
        Some(b"prepared candidate".to_vec())
    );
    assert_eq!(evidence(&fixture.source), before);
    assert_eq!(
        Repository::storage_status(&fixture.source).unwrap().state,
        "quarantined"
    );
}
