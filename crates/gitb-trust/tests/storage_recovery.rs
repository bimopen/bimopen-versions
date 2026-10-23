// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Public prepared-storage recovery fixtures; no protected-key provider access.
use gitb_core::{
    Change, CommitRequest, ContentId, DomainId, ElementId, NodeId, PreparedRecoveryLimits,
    ProjectId, Repository, TransactionId, UserId,
    identity::{
        crypto::{MemorySigner, Signer},
        policy::{
            ControlChange, Permission, PolicyState, SignedControlRecord, Subject, TrustAnchor,
        },
        trust::{TRUST_PROFILE, TrustEnrollment},
    },
    storage_delta::DeltaReport,
};
use gitb_trust::{PendingPolicyOperation, TrustStore, storage_recovery::recover_prepared};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize, Deserialize)]
struct TableCount {
    name: String,
    rows: u64,
}
#[derive(Clone, Serialize, Deserialize)]
struct Floor {
    version: u16,
    project: ProjectId,
    replica: NodeId,
    sequence: u64,
    previous: Option<ContentId>,
    delta: Option<DeltaReport>,
    logical_profile: String,
    tables: Vec<TableCount>,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Witness {
    Completed { floor: Floor },
    Prepared { prior: Floor, next: Floor },
}
#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u16,
    witness: Witness,
    checksum: ContentId,
}
#[derive(Serialize)]
struct Body<'a> {
    version: u16,
    witness: &'a Witness,
}

fn mark_prepared(path: &Path) {
    let guard = path.join(".gitb-storage");
    let envelope: Envelope =
        serde_json::from_slice(&fs::read(guard.join("witness.json")).unwrap()).unwrap();
    let Witness::Completed { floor: next } = envelope.witness else {
        panic!("fixture must be completed")
    };
    let previous = next.previous.unwrap();
    let prior: Floor = serde_json::from_slice(
        &fs::read(guard.join("floors").join(format!("{previous}.json"))).unwrap(),
    )
    .unwrap();
    let witness = Witness::Prepared { prior, next };
    let mut bytes = b"gitb/storage-witness/v1\0".to_vec();
    bytes.extend(
        serde_json::to_vec(&Body {
            version: 1,
            witness: &witness,
        })
        .unwrap(),
    );
    fs::write(
        guard.join("witness.json"),
        serde_json::to_vec(&Envelope {
            version: 1,
            witness,
            checksum: ContentId::hash(&bytes),
        })
        .unwrap(),
    )
    .unwrap();
}
fn private_directory(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = path;
}
fn sign(
    policy: &PolicyState,
    root: &mut MemorySigner,
    change: ControlChange,
) -> SignedControlRecord {
    let body = policy.prepare_control(change, root.public_key().credential_id());
    let digest = body.digest().unwrap();
    SignedControlRecord::sign_record(body, root, digest).unwrap()
}
fn enrollment(policy: &PolicyState, root: &mut MemorySigner, key: u8) -> SignedControlRecord {
    sign(
        policy,
        root,
        ControlChange::Enroll {
            subject: Subject::User(UserId::from_bytes([key; 16])),
            public_key: MemorySigner::from_seed([key; 32]).public_key(),
            permissions: vec![Permission::Comment],
        },
    )
}
fn pin(store: &TrustStore, anchor: &TrustAnchor) {
    let enrollment = TrustEnrollment {
        profile: TRUST_PROFILE,
        project: anchor.project(),
        domain: anchor.domain(),
        root: *anchor.root(),
    };
    store
        .bootstrap(
            &enrollment,
            enrollment.fingerprint(),
            enrollment.digest().unwrap(),
        )
        .unwrap();
}
fn files(path: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for entry in fs::read_dir(path).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            out.extend(files(&entry.path()));
        } else {
            out.insert(entry.path(), fs::read(entry.path()).unwrap());
        }
    }
    out
}
struct Fixture {
    directory: tempfile::TempDir,
    source: PathBuf,
    store: TrustStore,
    repo: Option<Repository>,
    root: MemorySigner,
    anchor: TrustAnchor,
    policy: PolicyState,
}
impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        private_directory(directory.path());
        let source = directory.path().join("source");
        let root = MemorySigner::from_seed([3; 32]);
        let anchor = TrustAnchor::new(
            ProjectId::from_bytes([1; 16]),
            DomainId::from_bytes([2; 16]),
            root.public_key(),
        );
        let store = TrustStore::create_new(directory.path().join("account")).unwrap();
        pin(&store, &anchor);
        let repo = Repository::create(&source, anchor.project()).unwrap();
        repo.enable_authority_journal().unwrap();
        repo.register_authority(anchor.clone()).unwrap();
        let policy = PolicyState::new(anchor.clone());
        Self {
            directory,
            source,
            store,
            repo: Some(repo),
            root,
            anchor,
            policy,
        }
    }
    fn append(&mut self, record: SignedControlRecord) {
        self.repo
            .as_ref()
            .unwrap()
            .append_control(&self.anchor, record.record.previous, record.clone())
            .unwrap();
        self.policy.apply(record).unwrap();
    }
    fn close_prepared(&mut self) {
        drop(self.repo.take());
        mark_prepared(&self.source);
    }
    fn destination(&self) -> PathBuf {
        self.directory.path().join("recovered")
    }
    fn stage(&self, record: SignedControlRecord) -> ContentId {
        let pin = self
            .store
            .pin(self.anchor.project(), self.anchor.domain())
            .unwrap();
        let observed = pin.advance_verified_policy(&self.policy).unwrap();
        let mut next = self.policy.clone();
        next.apply(record.clone()).unwrap();
        let projected = observed.next().advance_verified_policy(&next).unwrap();
        self.store
            .stage(
                PendingPolicyOperation::AppendControl {
                    anchor: self.anchor.clone(),
                    remembered: None,
                    expected_policy: record.record.previous,
                    record,
                },
                &[observed],
                &[projected],
            )
            .unwrap()
            .id
    }
}

#[test]
fn prepared_control_is_published_then_exact_host_barrier_is_completed() {
    let mut f = Fixture::new();
    let record = enrollment(&f.policy, &mut f.root, 4);
    let id = f.stage(record.clone());
    f.append(record);
    f.close_prepared();
    let before = files(&f.source);
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    let confirmation = prepared.summary().confirmation;
    let receipt = recover_prepared(&f.store, prepared, f.destination(), confirmation).unwrap();
    assert!(receipt.independent_policy_verified);
    assert!(!receipt.shared_admission);
    assert!(!receipt.recovery.authorization_verified);
    assert_eq!(receipt.policy_operation.unwrap().id, id);
    assert!(f.store.pending(f.anchor.project()).unwrap().is_none());
    assert_eq!(
        f.store
            .pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        f.policy.head()
    );
    let recovered = Repository::open(f.destination()).unwrap();
    assert_eq!(
        recovered
            .authority_policy_snapshot(&f.anchor, None)
            .unwrap()
            .head(),
        f.policy.head()
    );
    assert_eq!(files(&f.source), before);
    assert!(matches!(
        Repository::open(&f.source),
        Err(gitb_core::Error::StorageQuarantined(_))
    ));
}

#[test]
fn competing_revocation_is_remembered_and_missing_pending_control_is_never_projected() {
    let mut f = Fixture::new();
    let enrolled = enrollment(&f.policy, &mut f.root, 4);
    f.append(enrolled);
    let pending_control = enrollment(&f.policy, &mut f.root, 5);
    let id = f.stage(pending_control);
    let revoke = sign(
        &f.policy,
        &mut f.root,
        ControlChange::Revoke {
            credential: MemorySigner::from_seed([4; 32])
                .public_key()
                .credential_id(),
        },
    );
    f.append(revoke);
    f.close_prepared();
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    let confirmation = prepared.summary().confirmation;
    assert!(recover_prepared(&f.store, prepared, f.destination(), confirmation).is_err());
    assert!(!f.destination().exists());
    assert_eq!(f.store.pending(f.anchor.project()).unwrap().unwrap().id, id);
    assert_eq!(
        f.store
            .guard()
            .unwrap()
            .recovery_pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        f.policy.head()
    );
}

#[test]
fn other_domain_revocation_is_learned_even_when_pending_target_does_not_match() {
    let mut f = Fixture::new();
    let mut other_root = MemorySigner::from_seed([8; 32]);
    let other = TrustAnchor::new(
        f.anchor.project(),
        DomainId::from_bytes([1; 16]),
        other_root.public_key(),
    );
    pin(&f.store, &other);
    f.repo
        .as_ref()
        .unwrap()
        .register_authority(other.clone())
        .unwrap();
    let mut other_policy = PolicyState::new(other.clone());
    let enrolled = enrollment(&other_policy, &mut other_root, 9);
    f.repo
        .as_ref()
        .unwrap()
        .append_control(&other, other_policy.head(), enrolled.clone())
        .unwrap();
    other_policy.apply(enrolled).unwrap();
    let pending = enrollment(&f.policy, &mut f.root, 4);
    let id = f.stage(pending);
    let revoke = sign(
        &other_policy,
        &mut other_root,
        ControlChange::Revoke {
            credential: MemorySigner::from_seed([9; 32])
                .public_key()
                .credential_id(),
        },
    );
    f.repo
        .as_ref()
        .unwrap()
        .append_control(&other, other_policy.head(), revoke.clone())
        .unwrap();
    other_policy.apply(revoke).unwrap();
    f.close_prepared();
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    let confirmation = prepared.summary().confirmation;
    assert!(recover_prepared(&f.store, prepared, f.destination(), confirmation).is_err());
    let guard = f.store.guard().unwrap();
    assert_eq!(guard.pending(f.anchor.project()).unwrap().unwrap().id, id);
    assert_eq!(
        guard
            .recovery_pin(other.project(), other.domain())
            .unwrap()
            .checkpoint()
            .head,
        other_policy.head()
    );
    assert!(!f.destination().exists());
}

#[test]
fn confirmation_failure_has_no_host_or_destination_effect() {
    let mut f = Fixture::new();
    let record = enrollment(&f.policy, &mut f.root, 4);
    f.append(record);
    f.close_prepared();
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    let before = f.store.status().unwrap().generation;
    assert!(
        recover_prepared(
            &f.store,
            prepared,
            f.destination(),
            ContentId::from_bytes([255; 32])
        )
        .is_err()
    );
    assert_eq!(f.store.status().unwrap().generation, before);
    assert!(!f.destination().exists());
}

#[test]
fn unpinned_declared_domain_cannot_be_imported_as_trusted() {
    let mut f = Fixture::new();
    let record = enrollment(&f.policy, &mut f.root, 4);
    f.append(record);
    f.close_prepared();
    let unpinned = TrustStore::create_new(f.directory.path().join("empty-account")).unwrap();
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    let confirmation = prepared.summary().confirmation;
    assert!(recover_prepared(&unpinned, prepared, f.destination(), confirmation).is_err());
    assert!(unpinned.status().unwrap().pins.is_empty());
    assert!(!f.destination().exists());
}

#[test]
fn unsigned_draft_recovery_needs_no_imported_authority_and_preserves_exact_history() {
    let directory = tempfile::tempdir().unwrap();
    private_directory(directory.path());
    let source = directory.path().join("source");
    let destination = directory.path().join("recovered");
    let store = TrustStore::create_new(directory.path().join("account")).unwrap();
    let repo = Repository::create(&source, ProjectId::from_bytes([10; 16])).unwrap();
    let request = CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([11; 16]),
        expected_head: None,
        message: "Prepared draft fixture".into(),
        changes: vec![Change {
            element: ElementId::from_bytes([12; 16]),
            expected: None,
            value: Some(b"retained raw draft".to_vec()),
        }],
    };
    let revision = repo.commit(&request).unwrap().revision;
    drop(repo);
    mark_prepared(&source);
    let prepared =
        Repository::prepare_storage_recovery(&source, PreparedRecoveryLimits::default()).unwrap();
    let confirmation = prepared.summary().confirmation;
    let receipt = recover_prepared(&store, prepared, &destination, confirmation).unwrap();
    assert!(receipt.policy_operation.is_none());
    let recovered = Repository::open(destination).unwrap();
    assert_eq!(recovered.head("main").unwrap(), Some(revision));
    assert_eq!(recovered.commit(&request).unwrap().revision, revision);
}

#[test]
fn incompatible_first_domain_does_not_hide_later_valid_revocation() {
    let mut f = Fixture::new();
    let earlier_root = MemorySigner::from_seed([8; 32]);
    let earlier = TrustAnchor::new(
        f.anchor.project(),
        DomainId::from_bytes([1; 16]),
        earlier_root.public_key(),
    );
    // This earlier declaration is deliberately not independently enrolled.
    f.repo
        .as_ref()
        .unwrap()
        .register_authority(earlier)
        .unwrap();
    let enrolled = enrollment(&f.policy, &mut f.root, 4);
    f.append(enrolled);
    let target = enrollment(&f.policy, &mut f.root, 5);
    let pending = f.stage(target);
    let revoke = sign(
        &f.policy,
        &mut f.root,
        ControlChange::Revoke {
            credential: MemorySigner::from_seed([4; 32])
                .public_key()
                .credential_id(),
        },
    );
    f.append(revoke);
    f.close_prepared();
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    let confirmation = prepared.summary().confirmation;
    assert!(recover_prepared(&f.store, prepared, f.destination(), confirmation).is_err());
    let guard = f.store.guard().unwrap();
    assert_eq!(
        guard.pending(f.anchor.project()).unwrap().unwrap().id,
        pending
    );
    assert_eq!(
        guard
            .recovery_pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        f.policy.head()
    );
    assert!(!f.destination().exists());
}

#[test]
fn independently_known_newer_fork_cannot_be_replaced_by_prepared_policy() {
    let mut f = Fixture::new();
    let enrolled = enrollment(&f.policy, &mut f.root, 4);
    f.append(enrolled);
    let revoke = sign(
        &f.policy,
        &mut f.root,
        ControlChange::Revoke {
            credential: MemorySigner::from_seed([4; 32])
                .public_key()
                .credential_id(),
        },
    );
    let mut known = f.policy.clone();
    known.apply(revoke).unwrap();
    let pin = f.store.pin(f.anchor.project(), f.anchor.domain()).unwrap();
    f.store
        .advance(&pin.advance_verified_policy(&known).unwrap())
        .unwrap();
    let fork = enrollment(&f.policy, &mut f.root, 5);
    f.append(fork);
    f.close_prepared();
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    let confirmation = prepared.summary().confirmation;
    assert!(recover_prepared(&f.store, prepared, f.destination(), confirmation).is_err());
    assert_eq!(
        f.store
            .pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        known.head()
    );
    assert!(!f.destination().exists());
}

#[test]
fn nonzero_known_domain_cannot_be_omitted_from_recovery() {
    let mut f = Fixture::new();
    let record = enrollment(&f.policy, &mut f.root, 4);
    f.append(record);
    let mut other_root = MemorySigner::from_seed([8; 32]);
    let other = TrustAnchor::new(
        f.anchor.project(),
        DomainId::from_bytes([7; 16]),
        other_root.public_key(),
    );
    pin(&f.store, &other);
    let mut known = PolicyState::new(other.clone());
    let record = enrollment(&known, &mut other_root, 9);
    known.apply(record).unwrap();
    let pin = f.store.pin(other.project(), other.domain()).unwrap();
    f.store
        .advance(&pin.advance_verified_policy(&known).unwrap())
        .unwrap();
    f.close_prepared();
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    let confirmation = prepared.summary().confirmation;
    assert!(recover_prepared(&f.store, prepared, f.destination(), confirmation).is_err());
    assert_eq!(
        f.store
            .pin(other.project(), other.domain())
            .unwrap()
            .checkpoint()
            .head,
        known.head()
    );
    assert!(!f.destination().exists());
}

#[test]
fn substituted_root_and_existing_destination_are_refused() {
    let mut f = Fixture::new();
    let record = enrollment(&f.policy, &mut f.root, 4);
    f.append(record);
    f.close_prepared();
    let wrong = TrustStore::create_new(f.directory.path().join("wrong-account")).unwrap();
    let foreign = TrustAnchor::new(
        f.anchor.project(),
        f.anchor.domain(),
        MemorySigner::from_seed([99; 32]).public_key(),
    );
    pin(&wrong, &foreign);
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    let confirmation = prepared.summary().confirmation;
    assert!(recover_prepared(&wrong, prepared, f.destination(), confirmation).is_err());
    assert_eq!(
        wrong
            .pin(foreign.project(), foreign.domain())
            .unwrap()
            .root(),
        *foreign.root()
    );
    fs::create_dir(f.destination()).unwrap();
    fs::write(f.destination().join("retained"), b"do not overwrite").unwrap();
    let before = files(&f.destination());
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    let confirmation = prepared.summary().confirmation;
    assert!(recover_prepared(&f.store, prepared, f.destination(), confirmation).is_err());
    assert_eq!(files(&f.destination()), before);
}

#[test]
fn library_rejects_host_store_inside_source_or_destination() {
    let mut f = Fixture::new();
    let record = enrollment(&f.policy, &mut f.root, 4);
    f.append(record);
    f.close_prepared();
    private_directory(&f.source);
    let embedded = TrustStore::create_new(f.source.join("account")).unwrap();
    pin(&embedded, &f.anchor);
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    let confirmation = prepared.summary().confirmation;
    let before = embedded.status().unwrap().generation;
    assert!(recover_prepared(&embedded, prepared, f.destination(), confirmation).is_err());
    assert_eq!(embedded.status().unwrap().generation, before);
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    let confirmation = prepared.summary().confirmation;
    let inside = f.store.path().join("recovered");
    assert!(recover_prepared(&f.store, prepared, &inside, confirmation).is_err());
    assert!(!inside.exists());
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    let confirmation = prepared.summary().confirmation;
    let nested = f.source.join("recovered");
    let before_source = files(&f.source);
    assert!(recover_prepared(&f.store, prepared, &nested, confirmation).is_err());
    assert_eq!(files(&f.source), before_source);
    assert!(!nested.exists());
}

#[test]
fn valid_revocation_is_remembered_before_unexpected_source_staging_is_refused() {
    let mut f = Fixture::new();
    let enrolled = enrollment(&f.policy, &mut f.root, 4);
    f.append(enrolled);
    let revoke = sign(
        &f.policy,
        &mut f.root,
        ControlChange::Revoke {
            credential: MemorySigner::from_seed([4; 32])
                .public_key()
                .credential_id(),
        },
    );
    f.append(revoke);
    f.close_prepared();
    // Deliberate fixture corruption only: source no longer has the exact
    // proposed marker-plus-counts state, but retained signed policy is valid.
    {
        let database = redb::Database::open(f.source.join("repository.redb")).unwrap();
        let tx = database.begin_write().unwrap();
        tx.open_table(redb::TableDefinition::<&str, &[u8]>::new("branches"))
            .unwrap()
            .insert("unexpected", &[][..])
            .unwrap();
        tx.commit().unwrap();
    }
    let prepared =
        Repository::prepare_storage_recovery(&f.source, PreparedRecoveryLimits::default()).unwrap();
    assert_eq!(
        prepared.summary().actual,
        gitb_core::PreparedActualState::Unexpected
    );
    let confirmation = prepared.summary().confirmation;
    let before_source = files(&f.source);
    assert!(recover_prepared(&f.store, prepared, f.destination(), confirmation).is_err());
    assert_eq!(
        f.store
            .pin(f.anchor.project(), f.anchor.domain())
            .unwrap()
            .checkpoint()
            .head,
        f.policy.head()
    );
    assert!(!f.destination().exists());
    assert_eq!(files(&f.source), before_source);
}
