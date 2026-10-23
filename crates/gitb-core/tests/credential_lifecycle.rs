// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]
use gitb_core::{
    ActionId, BranchBinding, BranchId, Change, CommitRequest, ContentId, DomainId, ElementId,
    EnrollmentId, Limits, MaintenanceLimits, NodeId, ProjectId, RealizationContext, Repository,
    SessionId, SignedEditRequest, TransactionId, UserId,
    edit::{EditPackage, ReadExpectation},
    identity::{
        action::{ActionBody, Operation, SigningIntent, sign_action},
        crypto::{MemorySigner, Signer},
        dossier::PresentedPolicyDecision,
        enrollment::{
            ENROLLMENT_PROFILE, EnrollmentChallenge, EnrollmentProof, EnrollmentPurpose,
            SignedEnrollmentChallenge,
        },
        policy::{
            ControlChange, Permission, PolicyState, SignedControlRecord, Subject, TrustAnchor,
        },
    },
};
use std::io::{self, Write};

struct Fixture {
    temp: tempfile::TempDir,
    repo: Repository,
    anchor: TrustAnchor,
    policy: PolicyState,
    root: MemorySigner,
    user: MemorySigner,
    branch: BranchId,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let project = ProjectId::from_bytes([1; 16]);
        let repo = Repository::create(temp.path().join("source"), project).unwrap();
        repo.enable_authority_journal().unwrap();
        let root = MemorySigner::from_seed([2; 32]);
        let user = MemorySigner::from_seed([3; 32]);
        let anchor = TrustAnchor::new(project, DomainId::from_bytes([4; 16]), root.public_key());
        repo.register_authority(anchor.clone()).unwrap();
        let branch = BranchId::from_bytes([6; 16]);
        repo.enable_signed_realization(&[BranchBinding {
            name: "main".into(),
            branch,
            domain: anchor.domain(),
        }])
        .unwrap();
        let mut f = Self {
            temp,
            repo,
            policy: PolicyState::new(anchor.clone()),
            anchor,
            root,
            user,
            branch,
        };
        f.append(ControlChange::Enroll {
            subject: actor(),
            public_key: f.user.public_key(),
            permissions: vec![Permission::Edit],
        });
        f
    }
    fn signed(&mut self, change: ControlChange) -> SignedControlRecord {
        let record = self
            .policy
            .prepare_control(change, self.root.public_key().credential_id());
        let confirmation = record.digest().unwrap();
        SignedControlRecord::sign_record(record, &mut self.root, confirmation).unwrap()
    }
    fn append(&mut self, change: ControlChange) -> SignedControlRecord {
        let record = self.signed(change);
        self.repo
            .append_control(&self.anchor, self.policy.head(), record.clone())
            .unwrap();
        self.policy.apply(record.clone()).unwrap();
        record
    }
    fn strict(&mut self) {
        let activation = self.signed(ControlChange::RequireCredentialProofs);
        self.repo
            .enable_credential_lifecycle(std::slice::from_ref(&activation))
            .unwrap();
        self.policy.apply(activation).unwrap();
    }
    fn recover(&mut self, seed: u8, id: u8) -> SignedControlRecord {
        let mut next = MemorySigner::from_seed([seed; 32]);
        let challenge = EnrollmentChallenge {
            profile: ENROLLMENT_PROFILE,
            project: self.anchor.project(),
            domain: self.anchor.domain(),
            anchor: self.anchor.head(),
            policy: self.policy.head(),
            id: EnrollmentId::from_bytes([id; 16]),
            subject: actor(),
            public_key: next.public_key(),
            device: node(),
            permissions: vec![Permission::Edit],
            purpose: EnrollmentPurpose::Recovery {
                previous: self.user.public_key().credential_id(),
            },
            issuer: self.root.public_key().credential_id(),
        };
        let confirmation = challenge.digest().unwrap();
        let challenge =
            SignedEnrollmentChallenge::sign(challenge, &mut self.root, confirmation).unwrap();
        let proof = EnrollmentProof::sign(challenge, &mut next).unwrap();
        let ceremony = proof.into_ceremony(&self.policy).unwrap();
        let record = self.append(ControlChange::CredentialLifecycle {
            ceremony: Box::new(ceremony),
        });
        self.user = next;
        record
    }
    fn edit(
        &mut self,
        n: u8,
        expected: Option<&[u8]>,
        value: &[u8],
        device: NodeId,
    ) -> SignedEditRequest {
        let expected = expected.map(Repository::blob_id);
        let package = EditPackage {
            project: self.anchor.project(),
            branch: self.branch,
            request: CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([n; 16]),
                expected_head: self.repo.head("main").unwrap(),
                message: "Credential lifecycle integration".into(),
                changes: vec![Change {
                    element: element(),
                    expected,
                    value: Some(value.to_vec()),
                }],
            },
            reads: vec![ReadExpectation {
                element: element(),
                expected,
            }],
            resources: vec![],
        };
        let action = sign_action(
            ActionBody {
                version: 1,
                profile: 1,
                project: self.anchor.project(),
                domain: self.anchor.domain(),
                id: ActionId::from_bytes([n; 16]),
                actor: actor(),
                credential: self.user.public_key().credential_id(),
                node: device,
                session: SessionId::from_bytes([8; 16]),
                policy: self.policy.head(),
                claimed_timestamp: None,
                sources: vec![],
                operation: Operation::Edit(package.edit_intent(Limits::default()).unwrap()),
            },
            &mut self.user,
            SigningIntent::Routine,
        )
        .unwrap();
        SignedEditRequest { action, package }
    }
    fn apply(
        &self,
        request: &SignedEditRequest,
    ) -> gitb_core::Result<gitb_core::RealizationReceipt> {
        apply(&self.repo, &self.anchor, &self.policy, request)
    }
}
fn actor() -> Subject {
    Subject::User(UserId::from_bytes([5; 16]))
}
fn node() -> NodeId {
    NodeId::from_bytes([7; 16])
}
fn element() -> ElementId {
    ElementId::from_bytes([9; 16])
}
fn apply(
    repo: &Repository,
    anchor: &TrustAnchor,
    policy: &PolicyState,
    request: &SignedEditRequest,
) -> gitb_core::Result<gitb_core::RealizationReceipt> {
    repo.realize_edit(
        RealizationContext {
            anchor,
            remembered_policy: Some(policy.head()),
            expected_policy: policy.head(),
        },
        request,
    )
}

#[test]
fn signed_upgrade_recovery_and_independent_restore_preserve_historic_realizations() {
    let mut f = Fixture::new();
    let legacy = f.edit(1, None, b"legacy", node());
    let original = f.apply(&legacy).unwrap();
    let old_credential = f.user.public_key().credential_id();
    f.strict();
    let unbound = f.edit(2, Some(b"legacy"), b"unbound", node());
    assert!(f.apply(&unbound).is_err());
    let recovery = f.recover(10, 11);
    assert_eq!(
        f.repo
            .enrollment_receipt(f.anchor.domain(), EnrollmentId::from_bytes([11; 16]))
            .unwrap(),
        recovery.id().unwrap()
    );
    let wrong_device = f.edit(
        3,
        Some(b"legacy"),
        b"wrong device",
        NodeId::from_bytes([99; 16]),
    );
    assert!(f.apply(&wrong_device).is_err());
    let current = f.edit(4, Some(b"legacy"), b"recovered", node());
    let latest = f.apply(&current).unwrap();
    let retry = f.apply(&legacy).unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.revision, original.revision);
    assert!(matches!(
        retry.presented_policy_decision,
        PresentedPolicyDecision::Denied { .. }
    ));
    assert_eq!(f.repo.head("main").unwrap(), Some(latest.revision));
    assert!(f.repo.project_credential(old_credential).is_ok());
    let file = f.temp.path().join("complete.backup");
    let report = f
        .repo
        .export_backup(&file, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(
        (
            report.verification.project_credentials,
            report.verification.enrollment_challenges,
            report.verification.edit_realizations
        ),
        (3, 1, 2)
    );
    assert_eq!(&std::fs::read(&file).unwrap()[..8], b"GBBACK\x04\0");
    drop(f.repo);
    std::fs::remove_dir_all(f.temp.path().join("source")).unwrap();
    let (restored, _) = Repository::restore_backup(
        &file,
        f.temp.path().join("restored"),
        Some(report.snapshot),
        MaintenanceLimits::default(),
    )
    .unwrap();
    assert_eq!(
        restored.value(original.revision, element()).unwrap(),
        Some(b"legacy".to_vec())
    );
    assert_eq!(
        restored.value(latest.revision, element()).unwrap(),
        Some(b"recovered".to_vec())
    );
    assert!(
        apply(&restored, &f.anchor, &f.policy, &legacy)
            .unwrap()
            .replayed
    );
    assert!(
        apply(&restored, &f.anchor, &f.policy, &current)
            .unwrap()
            .replayed
    );
    let snapshot = restored
        .authority_policy_snapshot(&f.anchor, Some(f.policy.head()))
        .unwrap();
    assert!(snapshot.credential_proofs_required());
    assert_eq!(snapshot.head(), f.policy.head());
    let mut reexport = Vec::new();
    restored
        .write_backup(&mut reexport, MaintenanceLimits::default())
        .unwrap();
    assert_eq!(reexport, std::fs::read(file).unwrap());
}

struct MutatingOutput<'a> {
    data: Vec<u8>,
    mutation: Option<Box<dyn FnOnce() + 'a>>,
}
impl Write for MutatingOutput<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(mutation) = self.mutation.take() {
            mutation();
        }
        self.data.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
#[test]
fn backup_pins_old_credential_history_while_new_recovery_commits() {
    let mut f = Fixture::new();
    f.strict();
    f.recover(10, 11);
    let old_head = f.policy.head();
    let repo = &f.repo;
    let anchor = &f.anchor;
    let root = &mut f.root;
    let policy = &mut f.policy;
    let mut output = MutatingOutput {
        data: vec![],
        mutation: Some(Box::new(|| {
            let change = ControlChange::Revoke {
                credential: f.user.public_key().credential_id(),
            };
            let body = policy.prepare_control(change, root.public_key().credential_id());
            let confirmation = body.digest().unwrap();
            let signed = SignedControlRecord::sign_record(body, root, confirmation).unwrap();
            repo.append_control(anchor, policy.head(), signed.clone())
                .unwrap();
            policy.apply(signed).unwrap();
        })),
    };
    let report = f
        .repo
        .write_backup(&mut output, MaintenanceLimits::default())
        .unwrap();
    assert!(output.mutation.is_none());
    let data = std::mem::take(&mut output.data);
    drop(output);
    assert_ne!(f.policy.head(), old_head);
    assert_eq!(report.verification.authority_controls, 3);
    assert_eq!(
        f.repo
            .verify(MaintenanceLimits::default())
            .unwrap()
            .authority_controls,
        4
    );
    let file = f.temp.path().join("pinned.backup");
    std::fs::write(&file, data).unwrap();
    let (restored, _) = Repository::restore_backup(
        file,
        f.temp.path().join("pinned-restored"),
        Some(report.snapshot),
        MaintenanceLimits::default(),
    )
    .unwrap();
    let historic = restored
        .authority_policy_snapshot(&f.anchor, Some(old_head))
        .unwrap();
    assert_eq!(historic.head(), old_head);
    assert!(
        restored
            .authority_policy_snapshot(&f.anchor, Some(f.policy.head()))
            .is_err()
    );
}

fn u64_at(bytes: &[u8], cursor: &mut usize) -> u64 {
    let out = u64::from_be_bytes(bytes[*cursor..*cursor + 8].try_into().unwrap());
    *cursor += 8;
    out
}
fn field(bytes: &[u8], cursor: &mut usize) -> std::ops::Range<usize> {
    let length = u64_at(bytes, cursor) as usize;
    let start = *cursor;
    *cursor += length;
    start..*cursor
}
fn resign_checksum(bytes: &mut Vec<u8>) {
    bytes.truncate(bytes.len() - 32);
    let digest = ContentId::hash(bytes);
    bytes.extend_from_slice(digest.as_bytes());
}
#[test]
fn checksum_correct_hostile_credential_indexes_and_profile_downgrade_are_not_published() {
    let mut f = Fixture::new();
    f.strict();
    f.recover(10, 11);
    let mut original = vec![];
    f.repo
        .write_backup(&mut original, MaintenanceLimits::default())
        .unwrap();
    let mut cursor = 24;
    let counts: Vec<_> = (0..13).map(|_| u64_at(&original, &mut cursor)).collect();
    for _ in 0..counts[0] {
        cursor += 32;
        field(&original, &mut cursor);
    }
    for _ in 0..counts[1] {
        field(&original, &mut cursor);
        let tag = original[cursor];
        cursor += 1;
        if tag == 1 {
            cursor += 32;
        }
    }
    cursor += counts[2] as usize * 80;
    for count in &counts[3..11] {
        for _ in 0..*count {
            field(&original, &mut cursor);
            field(&original, &mut cursor);
        }
    }
    let credential_section = cursor;
    let mut credential_values = vec![];
    for _ in 0..counts[11] {
        field(&original, &mut cursor);
        credential_values.push(field(&original, &mut cursor));
    }
    field(&original, &mut cursor);
    let challenge_value = field(&original, &mut cursor);
    assert_eq!(cursor, original.len() - 32);
    let mut altered_challenge = original.clone();
    altered_challenge[challenge_value.start] ^= 1;
    resign_checksum(&mut altered_challenge);
    let mut altered_credential = original.clone();
    // Syntactically valid JSON with a different enrolled logical device.
    let device = node().to_string();
    let target = credential_values
        .iter()
        .find_map(|range| {
            original[range.clone()]
                .windows(device.len())
                .position(|s| s == device.as_bytes())
                .map(|p| range.start + p)
        })
        .unwrap();
    altered_credential[target] = b'8';
    resign_checksum(&mut altered_credential);
    let mut downgraded = original[..credential_section].to_vec();
    downgraded.drain(24 + 11 * 8..24 + 13 * 8);
    downgraded[6] = 3;
    downgraded.extend_from_slice(&[0; 32]);
    resign_checksum(&mut downgraded);
    for (name, bytes) in [
        ("challenge", altered_challenge),
        ("credential", altered_credential),
        ("downgrade", downgraded),
    ] {
        let file = f.temp.path().join(format!("{name}.backup"));
        let destination = f.temp.path().join(format!("{name}-restored"));
        std::fs::write(&file, bytes).unwrap();
        assert!(
            Repository::restore_backup(&file, &destination, None, MaintenanceLimits::default())
                .is_err(),
            "hostile {name} must fail even without a pinned checksum"
        );
        assert!(!destination.exists());
    }
}

#[test]
fn checksum_correct_legacy_realization_cannot_claim_post_activation_eligibility() {
    let mut f = Fixture::new();
    let legacy = f.edit(1, None, b"historic", node());
    f.apply(&legacy).unwrap();
    f.strict();
    let mut original = vec![];
    f.repo
        .write_backup(&mut original, MaintenanceLimits::default())
        .unwrap();
    let mut cursor = 24;
    let counts: Vec<_> = (0..13).map(|_| u64_at(&original, &mut cursor)).collect();
    for _ in 0..counts[0] {
        cursor += 32;
        field(&original, &mut cursor);
    }
    for _ in 0..counts[1] {
        field(&original, &mut cursor);
        let tag = original[cursor];
        cursor += 1;
        if tag == 1 {
            cursor += 32;
        }
    }
    cursor += counts[2] as usize * 80;
    // Skip through authority, branch identities, descriptors and resources.
    for count in &counts[3..9] {
        for _ in 0..*count {
            field(&original, &mut cursor);
            field(&original, &mut cursor);
        }
    }
    assert_eq!(counts[9], 1);
    field(&original, &mut cursor);
    let value = field(&original, &mut cursor);
    let record: serde_json::Value = serde_json::from_slice(&original[value.clone()]).unwrap();
    let previous = record["realized_policy"].as_str().unwrap();
    assert_ne!(previous, f.policy.head().to_string());
    let body = std::str::from_utf8(&original[value.clone()]).unwrap();
    let replacement = body.replace(
        &format!("\"realized_policy\":\"{previous}\""),
        &format!("\"realized_policy\":\"{}\"", f.policy.head()),
    );
    assert_eq!(value.len(), replacement.len());
    original[value].copy_from_slice(replacement.as_bytes());
    resign_checksum(&mut original);
    let file = f.temp.path().join("forged-eligibility.backup");
    let destination = f.temp.path().join("forged-eligibility");
    std::fs::write(&file, original).unwrap();
    let error = Repository::restore_backup(file, &destination, None, MaintenanceLimits::default())
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("post-activation realization"),
        "unexpected failure: {error}"
    );
    assert!(!destination.exists());
}
