// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independently confirmed root pins and verified local checkpoint advancement.
//!
//! An imported root declaration is public evidence, never its own source of
//! trust. The host supplies a fingerprint obtained through a trusted channel and
//! confirms the exact enrollment context. These APIs cannot authenticate that
//! channel, establish human presence, detect unseen updates, or protect a local
//! store against an attacker who can replace the store and all remembered pins.

use super::{
    crypto::PublicKey,
    policy::{MAX_CONTROL_RECORDS, PolicyError, PolicyState, SignedControlRecord, TrustAnchor},
};
use crate::{ContentId, DomainId, ProjectId};
use serde::{Deserialize, Serialize};
use std::{fmt, io, str::FromStr};
use thiserror::Error;

pub const TRUST_PROFILE: u16 = 1;
pub const MAX_TRUST_RECORD_BYTES: usize = 1_024;
pub const MAX_CHECKPOINT_PROOF_BYTES: usize = 128 * 1_024 * 1_024;

/// Full domain-separated SHA-256 fingerprint of an Ed25519 root public key.
/// Computing or displaying one does not establish trust in that key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RootFingerprint(ContentId);

impl RootFingerprint {
    pub fn of(root: PublicKey) -> Self {
        let mut bytes = b"gitb/trust/root-fingerprint/ed25519/v1\0".to_vec();
        bytes.extend_from_slice(root.as_bytes());
        Self(ContentId::hash(&bytes))
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        self.0.as_bytes()
    }
}

impl fmt::Display for RootFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for RootFingerprint {
    type Err = crate::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Ok(Self(value.parse()?))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyCheckpoint {
    pub sequence: u64,
    pub head: ContentId,
}

/// Public proposed context; it carries no self-authenticating trust assertion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustEnrollment {
    pub profile: u16,
    pub project: ProjectId,
    pub domain: DomainId,
    pub root: PublicKey,
}

impl TrustEnrollment {
    pub fn fingerprint(&self) -> RootFingerprint {
        RootFingerprint::of(self.root)
    }

    /// Canonical confirmation bytes are separate from every existing policy ID.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, TrustError> {
        require_profile(self.profile)?;
        let mut bytes = b"gitb/trust/enrollment/v1\0".to_vec();
        bytes.extend_from_slice(&self.profile.to_be_bytes());
        bytes.extend_from_slice(self.project.as_bytes());
        bytes.extend_from_slice(self.domain.as_bytes());
        bytes.extend_from_slice(self.root.as_bytes());
        Ok(bytes)
    }

    pub fn digest(&self) -> Result<ContentId, TrustError> {
        Ok(ContentId::hash(&self.canonical_bytes()?))
    }

    /// `independent_fingerprint` must come from a trusted channel, not from this
    /// imported declaration. `confirmation` acknowledges this exact project,
    /// domain, and key. Their provenance and the confirmation UI belong to the
    /// host; matching bytes cannot prove a human inspected them.
    pub fn confirm(
        &self,
        independent_fingerprint: RootFingerprint,
        confirmation: ContentId,
    ) -> Result<TrustPin, TrustError> {
        let digest = self.digest()?;
        if independent_fingerprint != self.fingerprint() {
            return Err(TrustError::Fingerprint);
        }
        if confirmation != digest {
            return Err(TrustError::Confirmation);
        }
        let anchor = TrustAnchor::new(self.project, self.domain, self.root);
        Ok(TrustPin {
            record: TrustPinRecord {
                profile: TRUST_PROFILE,
                project: self.project,
                domain: self.domain,
                root: self.root,
                checkpoint: PolicyCheckpoint {
                    sequence: 0,
                    head: anchor.head(),
                },
            },
        })
    }

    /// Bounded canonical JSON transport; decoding does not confirm enrollment.
    pub fn decode(bytes: &[u8]) -> Result<Self, TrustError> {
        let value: Self = decode_canonical(bytes, MAX_TRUST_RECORD_BYTES)?;
        value.canonical_bytes()?;
        Ok(value)
    }
}

/// Persisted public data. Deserializing this type does not establish trust.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustPinRecord {
    pub profile: u16,
    pub project: ProjectId,
    pub domain: DomainId,
    pub root: PublicKey,
    pub checkpoint: PolicyCheckpoint,
}

impl TrustPinRecord {
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, TrustError> {
        self.validate()?;
        encode_canonical(self, MAX_TRUST_RECORD_BYTES)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, TrustError> {
        let value: Self = decode_canonical(bytes, MAX_TRUST_RECORD_BYTES)?;
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<(), TrustError> {
        require_profile(self.profile)?;
        if self.checkpoint.sequence > MAX_CONTROL_RECORDS as u64 {
            return Err(TrustError::Limit);
        }
        let anchor = TrustAnchor::new(self.project, self.domain, self.root).head();
        if (self.checkpoint.sequence == 0) != (self.checkpoint.head == anchor) {
            return Err(TrustError::LocalRecord);
        }
        Ok(())
    }
}

/// A host-confirmed root and its independently remembered policy floor.
/// No generic deserializer turns imported project data into this capability.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct TrustPin {
    record: TrustPinRecord,
}

impl TrustPin {
    /// Restore only from the host's independently protected local trust store.
    /// This validates structure, not origin, authenticity, or freshness. Never
    /// call it on a project declaration, backup, or peer-supplied trust record.
    /// A rolled-back or replaced trust store cannot be detected by this helper.
    pub fn restore_trusted_local_record(record: TrustPinRecord) -> Result<Self, TrustError> {
        record.validate()?;
        Ok(Self { record })
    }

    pub fn project(&self) -> ProjectId {
        self.record.project
    }

    pub fn domain(&self) -> DomainId {
        self.record.domain
    }

    pub fn root(&self) -> PublicKey {
        self.record.root
    }

    pub fn fingerprint(&self) -> RootFingerprint {
        RootFingerprint::of(self.root())
    }

    pub fn checkpoint(&self) -> PolicyCheckpoint {
        self.record.checkpoint
    }

    pub fn anchor(&self) -> TrustAnchor {
        TrustAnchor::new(self.project(), self.domain(), self.root())
    }

    pub fn record(&self) -> &TrustPinRecord {
        &self.record
    }

    /// Fast path for an already verified portable policy. It checks the exact
    /// anchor and remembered sequence/head without copying or replaying history.
    /// The result still needs a durable host compare-and-swap against `prior`;
    /// this method neither persists a checkpoint nor establishes global freshness.
    pub fn advance_verified_policy(
        &self,
        policy: &PolicyState,
    ) -> Result<VerifiedCheckpointAdvance, TrustError> {
        if policy.project() != self.project()
            || policy.domain() != self.domain()
            || policy.anchor_head() != self.anchor().head()
        {
            return Err(TrustError::Context);
        }
        let target_sequence = policy.records().len() as u64;
        let prior = self.checkpoint();
        if target_sequence < prior.sequence {
            return Err(TrustError::Rollback);
        }
        // PolicyState has private fields and only retains successfully applied
        // controls. The next control's previous hash commits the entire prefix.
        let previous_head = if target_sequence == prior.sequence {
            policy.head()
        } else {
            policy.records()[prior.sequence as usize].record.previous
        };
        if previous_head != prior.head {
            return Err(TrustError::Fork);
        }
        let mut next = self.clone();
        next.record.checkpoint = PolicyCheckpoint {
            sequence: target_sequence,
            head: policy.head(),
        };
        Ok(VerifiedCheckpointAdvance {
            prior: self.clone(),
            next,
        })
    }
}

/// Bounded public full-prefix proof. Delegated administrator authorization
/// requires the verified prefix, not merely signatures after an old head hash.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointAdvanceProof {
    pub profile: u16,
    pub project: ProjectId,
    pub domain: DomainId,
    pub anchor: ContentId,
    pub previous: PolicyCheckpoint,
    pub target: PolicyCheckpoint,
    #[serde(deserialize_with = "deserialize_controls")]
    pub controls: Vec<SignedControlRecord>,
}

impl CheckpointAdvanceProof {
    /// Validate an untrusted full prefix once, then produce the same opaque CAS
    /// input as the verified-policy fast path. No local trust state is mutated.
    pub fn verify(&self, prior: &TrustPin) -> Result<VerifiedCheckpointAdvance, TrustError> {
        require_profile(self.profile)?;
        self.check_bounds()?;
        if self.project != prior.project()
            || self.domain != prior.domain()
            || self.anchor != prior.anchor().head()
            || self.previous != prior.checkpoint()
        {
            return Err(TrustError::Context);
        }
        if self.target.sequence != self.controls.len() as u64 {
            return Err(TrustError::Target);
        }
        if self.target.sequence < self.previous.sequence {
            return Err(TrustError::Rollback);
        }
        let mut policy = PolicyState::new(prior.anchor());
        for control in &self.controls {
            policy.apply(control.clone())?;
        }
        if self.target.head != policy.head() {
            return Err(TrustError::Target);
        }
        prior.advance_verified_policy(&policy)
    }

    pub fn canonical_bytes(&self) -> Result<Vec<u8>, TrustError> {
        require_profile(self.profile)?;
        self.check_bounds()?;
        encode_canonical(self, MAX_CHECKPOINT_PROOF_BYTES)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, TrustError> {
        let value: Self = decode_canonical(bytes, MAX_CHECKPOINT_PROOF_BYTES)?;
        require_profile(value.profile)?;
        value.check_bounds()?;
        Ok(value)
    }

    fn check_bounds(&self) -> Result<(), TrustError> {
        if self.controls.len() > MAX_CONTROL_RECORDS
            || self.previous.sequence > MAX_CONTROL_RECORDS as u64
            || self.target.sequence > MAX_CONTROL_RECORDS as u64
        {
            return Err(TrustError::Limit);
        }
        // Count with a capped writer, without allocating a second proof body.
        // Each record also enforces its existing canonical policy bounds.
        for control in &self.controls {
            control.record.canonical_bytes()?;
        }
        serialized_size(self, MAX_CHECKPOINT_PROOF_BYTES)?;
        Ok(())
    }
}

/// Verified lineage only, not a network receipt or shared admission decision.
/// A host must durably compare `prior` to its actual stored record and commit
/// `next` atomically. Exact `next` may be treated as an idempotent retry; a later
/// unrelated head does not prove that an earlier transition was persisted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedCheckpointAdvance {
    prior: TrustPin,
    next: TrustPin,
}

impl VerifiedCheckpointAdvance {
    pub fn prior(&self) -> &TrustPin {
        &self.prior
    }

    pub fn next(&self) -> &TrustPin {
        &self.next
    }
}

#[derive(Debug, Error)]
pub enum TrustError {
    #[error("unsupported trust profile")]
    Profile,
    #[error("root fingerprint differs from the independently verified fingerprint")]
    Fingerprint,
    #[error("trust enrollment requires confirmation of its exact context digest")]
    Confirmation,
    #[error("trust proof context differs from the independently pinned context")]
    Context,
    #[error("policy is older than the independently remembered checkpoint")]
    Rollback,
    #[error("policy diverges from the independently remembered checkpoint")]
    Fork,
    #[error("checkpoint proof does not reach its declared exact target")]
    Target,
    #[error("trust evidence exceeds its resource bound")]
    Limit,
    #[error("trust evidence is not bounded canonical JSON")]
    Encoding,
    #[error("local trust record has inconsistent checkpoint metadata")]
    LocalRecord,
    #[error(transparent)]
    Policy(#[from] PolicyError),
}

fn require_profile(profile: u16) -> Result<(), TrustError> {
    if profile != TRUST_PROFILE {
        return Err(TrustError::Profile);
    }
    Ok(())
}

fn deserialize_controls<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<SignedControlRecord>, D::Error> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = Vec<SignedControlRecord>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("at most 65536 signed policy controls")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> Result<Self::Value, A::Error> {
            let mut records = Vec::new();
            while let Some(record) = sequence.next_element::<SignedControlRecord>()? {
                if records.len() == MAX_CONTROL_RECORDS {
                    return Err(serde::de::Error::custom("too many trust proof controls"));
                }
                record
                    .record
                    .canonical_bytes()
                    .map_err(serde::de::Error::custom)?;
                records.push(record);
            }
            Ok(records)
        }
    }
    deserializer.deserialize_seq(Visitor)
}

struct CappedSize {
    size: usize,
    limit: usize,
}

impl io::Write for CappedSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let next = self
            .size
            .checked_add(bytes.len())
            .filter(|next| *next <= self.limit);
        self.size = next.ok_or_else(|| io::Error::other("trust evidence bound"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn serialized_size(value: &impl Serialize, limit: usize) -> Result<usize, TrustError> {
    let mut counter = CappedSize { size: 0, limit };
    serde_json::to_writer(&mut counter, value).map_err(|_| TrustError::Limit)?;
    Ok(counter.size)
}

fn encode_canonical(value: &impl Serialize, limit: usize) -> Result<Vec<u8>, TrustError> {
    let size = serialized_size(value, limit)?;
    let mut bytes = Vec::with_capacity(size);
    serde_json::to_writer(&mut bytes, value).map_err(|_| TrustError::Encoding)?;
    Ok(bytes)
}

fn decode_canonical<T: serde::de::DeserializeOwned + Serialize>(
    bytes: &[u8],
    limit: usize,
) -> Result<T, TrustError> {
    if bytes.len() > limit {
        return Err(TrustError::Limit);
    }
    let value: T = serde_json::from_slice(bytes).map_err(|_| TrustError::Encoding)?;
    // Compare the canonical serialization without allocating another large copy.
    struct Compare<'a> {
        input: &'a [u8],
        position: usize,
    }
    impl io::Write for Compare<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let end = self
                .position
                .checked_add(bytes.len())
                .filter(|end| *end <= self.input.len())
                .ok_or_else(|| io::Error::other("noncanonical trust evidence"))?;
            if self.input[self.position..end] != *bytes {
                return Err(io::Error::other("noncanonical trust evidence"));
            }
            self.position = end;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut compare = Compare {
        input: bytes,
        position: 0,
    };
    serde_json::to_writer(&mut compare, &value).map_err(|_| TrustError::Encoding)?;
    if compare.position != bytes.len() {
        return Err(TrustError::Encoding);
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        UserId,
        identity::{
            crypto::{MemorySigner, Signature, Signer},
            policy::{ControlChange, Permission, Subject},
        },
    };

    fn enrollment(root: PublicKey) -> TrustEnrollment {
        TrustEnrollment {
            profile: TRUST_PROFILE,
            project: ProjectId::from_bytes([1; 16]),
            domain: DomainId::from_bytes([2; 16]),
            root,
        }
    }

    fn fixture() -> (TrustPin, PolicyState, MemorySigner, MemorySigner) {
        let root = MemorySigner::from_seed([3; 32]);
        let user = MemorySigner::from_seed([4; 32]);
        let proposed = enrollment(root.public_key());
        let pin = proposed
            .confirm(proposed.fingerprint(), proposed.digest().unwrap())
            .unwrap();
        let policy = PolicyState::new(pin.anchor());
        (pin, policy, root, user)
    }

    fn apply(policy: &mut PolicyState, change: ControlChange, signer: &mut impl Signer) {
        let record = policy.prepare_control(change, signer.public_key().credential_id());
        let confirmation = record.digest().unwrap();
        let signed = SignedControlRecord::sign_record(record, signer, confirmation).unwrap();
        policy.apply(signed).unwrap();
    }

    fn enroll(policy: &mut PolicyState, root: &mut impl Signer, user: &impl Signer) {
        apply(
            policy,
            ControlChange::Enroll {
                subject: Subject::User(UserId::from_bytes([5; 16])),
                public_key: user.public_key(),
                permissions: vec![Permission::Edit, Permission::Administer],
            },
            root,
        );
    }

    fn proof(pin: &TrustPin, policy: &PolicyState) -> CheckpointAdvanceProof {
        CheckpointAdvanceProof {
            profile: TRUST_PROFILE,
            project: pin.project(),
            domain: pin.domain(),
            anchor: pin.anchor().head(),
            previous: pin.checkpoint(),
            target: PolicyCheckpoint {
                sequence: policy.records().len() as u64,
                head: policy.head(),
            },
            controls: policy.records().to_vec(),
        }
    }

    #[test]
    fn independent_fingerprint_and_enrollment_confirmation_vectors() {
        // RFC 8032 public key; hashes computed independently from fixed bytes.
        let root = PublicKey::from_bytes(
            hex::decode("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
                .unwrap()
                .try_into()
                .unwrap(),
        )
        .unwrap();
        let proposed = enrollment(root);
        assert_eq!(
            proposed.fingerprint().to_string(),
            "d5ea47736ab4b04ce1463bbe001ad8032f208864064b6dd90f3cfa4fc638e2ef"
        );
        assert_eq!(
            proposed.digest().unwrap().to_string(),
            "65bed169a28607868f8a0040c22a8255c42749b585a293d81e5e415009fa2585"
        );
        assert_ne!(
            proposed.fingerprint().as_bytes(),
            root.credential_id().as_bytes()
        );
        let restored: RootFingerprint = proposed.fingerprint().to_string().parse().unwrap();
        assert_eq!(restored, proposed.fingerprint());
        assert!(
            proposed
                .fingerprint()
                .to_string()
                .to_uppercase()
                .parse::<RootFingerprint>()
                .is_err()
        );
        assert!("abcd".parse::<RootFingerprint>().is_err());
        let pin = proposed
            .confirm(restored, proposed.digest().unwrap())
            .unwrap();
        assert_eq!(pin.checkpoint().sequence, 0);
        assert_eq!(pin.checkpoint().head, pin.anchor().head());
        assert_eq!(pin.fingerprint(), restored);
    }

    #[test]
    fn imported_declaration_needs_exact_independent_key_and_context() {
        let (pin, _, _, _) = fixture();
        let proposed = enrollment(pin.root());
        let other = MemorySigner::from_seed([9; 32]).public_key();
        assert!(matches!(
            proposed.confirm(RootFingerprint::of(other), proposed.digest().unwrap()),
            Err(TrustError::Fingerprint)
        ));
        assert!(matches!(
            proposed.confirm(
                proposed.fingerprint(),
                ContentId::hash(b"unrelated approval")
            ),
            Err(TrustError::Confirmation)
        ));
        let mut altered = proposed.clone();
        altered.domain = DomainId::from_bytes([9; 16]);
        assert!(matches!(
            altered.confirm(proposed.fingerprint(), proposed.digest().unwrap()),
            Err(TrustError::Confirmation)
        ));
        altered = proposed.clone();
        altered.project = ProjectId::from_bytes([8; 16]);
        assert!(matches!(
            altered.confirm(proposed.fingerprint(), proposed.digest().unwrap()),
            Err(TrustError::Confirmation)
        ));
        altered.profile = 2;
        assert!(matches!(altered.digest(), Err(TrustError::Profile)));
    }

    #[test]
    fn full_prefix_and_fast_verified_policy_produce_identical_advance() {
        let (initial, mut policy, mut root, mut user) = fixture();
        enroll(&mut policy, &mut root, &user);
        let prior = initial
            .advance_verified_policy(&policy)
            .unwrap()
            .next()
            .clone();
        // This second control requires replay of the first to authorize its
        // delegated issuer; a root key and an old head alone are insufficient.
        apply(
            &mut policy,
            ControlChange::SetPermissions {
                credential: user.public_key().credential_id(),
                permissions: vec![
                    Permission::Edit,
                    Permission::Comment,
                    Permission::Administer,
                ],
            },
            &mut user,
        );
        let evidence = proof(&prior, &policy);
        let bytes = evidence.canonical_bytes().unwrap();
        let decoded = CheckpointAdvanceProof::decode(&bytes).unwrap();
        let offline = decoded.verify(&prior).unwrap();
        let fast = prior.advance_verified_policy(&policy).unwrap();
        assert_eq!(offline, fast);
        assert_eq!(offline.prior(), &prior);
        assert_eq!(offline.next().checkpoint().sequence, 2);
        assert_eq!(offline.next().checkpoint().head, policy.head());
        assert_eq!(prior.checkpoint().sequence, 1); // No hidden persistence.
        assert_eq!(
            proof(offline.next(), &policy)
                .verify(offline.next())
                .unwrap()
                .prior(),
            offline.next()
        );
    }

    #[test]
    fn fast_path_rejects_rollback_fork_and_anchor_substitution() {
        let (initial, mut policy, mut root, user) = fixture();
        let old_policy = policy.clone();
        enroll(&mut policy, &mut root, &user);
        let remembered = initial
            .advance_verified_policy(&policy)
            .unwrap()
            .next()
            .clone();
        assert!(matches!(
            remembered.advance_verified_policy(&old_policy),
            Err(TrustError::Rollback)
        ));
        let mut fork = old_policy.clone();
        apply(&mut fork, ControlChange::RequireCredentialProofs, &mut root);
        assert!(matches!(
            remembered.advance_verified_policy(&fork),
            Err(TrustError::Fork)
        ));
        for anchor in [
            TrustAnchor::new(
                initial.project(),
                initial.domain(),
                MemorySigner::from_seed([9; 32]).public_key(),
            ),
            TrustAnchor::new(
                ProjectId::from_bytes([9; 16]),
                initial.domain(),
                initial.root(),
            ),
            TrustAnchor::new(
                initial.project(),
                DomainId::from_bytes([9; 16]),
                initial.root(),
            ),
        ] {
            assert!(matches!(
                initial.advance_verified_policy(&PolicyState::new(anchor)),
                Err(TrustError::Context)
            ));
        }
    }

    #[test]
    fn offline_proof_rejects_corrupt_signatures_gaps_targets_and_context() {
        let (initial, mut policy, mut root, user) = fixture();
        enroll(&mut policy, &mut root, &user);
        apply(
            &mut policy,
            ControlChange::RequireCredentialProofs,
            &mut root,
        );
        let valid = proof(&initial, &policy);
        for kind in 0..8 {
            let mut invalid = valid.clone();
            match kind {
                0 => invalid.controls[0].signature = Signature::from_bytes([0; 64]),
                1 => {
                    invalid.controls.remove(0);
                }
                2 => {
                    invalid.target.head = ContentId::hash(b"unseen target");
                }
                3 => {
                    invalid.controls.swap(0, 1);
                }
                4 => {
                    invalid.previous.head = ContentId::hash(b"invented floor");
                }
                5 => {
                    invalid.anchor = ContentId::hash(b"substituted root");
                }
                6 => {
                    invalid.project = ProjectId::from_bytes([9; 16]);
                }
                _ => {
                    invalid.target.sequence += 1;
                }
            };
            assert!(invalid.verify(&initial).is_err(), "corruption {kind}");
        }
        let remembered = initial
            .advance_verified_policy(&policy)
            .unwrap()
            .next()
            .clone();
        let truncated = proof(&remembered, &PolicyState::new(initial.anchor()));
        assert!(matches!(
            truncated.verify(&remembered),
            Err(TrustError::Rollback)
        ));
    }

    #[test]
    fn full_proof_cannot_hide_fork_behind_valid_later_signatures() {
        let (initial, mut policy, mut root, user) = fixture();
        enroll(&mut policy, &mut root, &user);
        let remembered = initial
            .advance_verified_policy(&policy)
            .unwrap()
            .next()
            .clone();
        let mut fork = PolicyState::new(initial.anchor());
        apply(&mut fork, ControlChange::RequireCredentialProofs, &mut root);
        // Still valid, root-signed control history, but not the remembered one.
        assert!(matches!(
            proof(&remembered, &fork).verify(&remembered),
            Err(TrustError::Fork)
        ));
    }

    #[test]
    fn trusted_local_record_restore_validates_zero_and_nonzero_metadata() {
        let (pin, mut policy, mut root, user) = fixture();
        let record = TrustPinRecord::decode(&pin.record().canonical_bytes().unwrap()).unwrap();
        assert_eq!(TrustPin::restore_trusted_local_record(record).unwrap(), pin);
        for (sequence, head, expected_limit) in [
            (0, ContentId::hash(b"not anchor"), false),
            (1, pin.anchor().head(), false),
            (
                MAX_CONTROL_RECORDS as u64 + 1,
                ContentId::hash(b"too many"),
                true,
            ),
        ] {
            let mut invalid = pin.record().clone();
            invalid.checkpoint = PolicyCheckpoint { sequence, head };
            let error = TrustPin::restore_trusted_local_record(invalid).unwrap_err();
            assert!(if expected_limit {
                matches!(error, TrustError::Limit)
            } else {
                matches!(error, TrustError::LocalRecord)
            });
        }
        enroll(&mut policy, &mut root, &user);
        let advanced = pin.advance_verified_policy(&policy).unwrap().next().clone();
        let decoded =
            TrustPinRecord::decode(&advanced.record().canonical_bytes().unwrap()).unwrap();
        assert_eq!(
            TrustPin::restore_trusted_local_record(decoded).unwrap(),
            advanced
        );
    }

    #[test]
    fn strict_json_transport_rejects_unknown_duplicate_and_noncanonical_data() {
        let (pin, policy, _, _) = fixture();
        let proposed = enrollment(pin.root());
        let bytes = serde_json::to_vec(&proposed).unwrap();
        assert_eq!(TrustEnrollment::decode(&bytes).unwrap(), proposed);
        assert!(TrustEnrollment::decode(&serde_json::to_vec_pretty(&proposed).unwrap()).is_err());
        let valid = proof(&pin, &policy).canonical_bytes().unwrap();
        assert!(CheckpointAdvanceProof::decode(&valid).is_ok());
        let mut trailing = valid.clone();
        trailing.push(b' ');
        assert!(matches!(
            CheckpointAdvanceProof::decode(&trailing),
            Err(TrustError::Encoding)
        ));
        let mut value: serde_json::Value = serde_json::from_slice(&valid).unwrap();
        value["unknown"] = serde_json::json!(true);
        assert!(CheckpointAdvanceProof::decode(&serde_json::to_vec(&value).unwrap()).is_err());
        let duplicate = String::from_utf8(valid)
            .unwrap()
            .replacen("{", "{\"profile\":1,", 1);
        assert!(CheckpointAdvanceProof::decode(duplicate.as_bytes()).is_err());
        assert!(TrustPinRecord::decode(&vec![b' '; MAX_TRUST_RECORD_BYTES + 1]).is_err());
    }

    #[test]
    fn proof_counts_and_streaming_byte_bound_reject_before_replay() {
        let (pin, mut policy, mut root, _) = fixture();
        apply(
            &mut policy,
            ControlChange::RequireCredentialProofs,
            &mut root,
        );
        let mut excessive = proof(&pin, &policy);
        excessive
            .controls
            .resize(MAX_CONTROL_RECORDS + 1, policy.records()[0].clone());
        assert!(matches!(excessive.verify(&pin), Err(TrustError::Limit)));
        let mut extreme_sequence = proof(&pin, &policy);
        extreme_sequence.target.sequence = u64::MAX;
        assert!(matches!(
            extreme_sequence.verify(&pin),
            Err(TrustError::Limit)
        ));
        assert!(serialized_size(&[1u8, 2, 3], 2).is_err());
        assert!(decode_canonical::<Vec<u8>>(b"[1,2,3]", 2).is_err());
        let mut counter = CappedSize {
            size: usize::MAX,
            limit: usize::MAX,
        };
        assert!(io::Write::write(&mut counter, b"x").is_err());
    }
}
