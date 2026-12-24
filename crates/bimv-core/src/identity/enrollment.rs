// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded public credential ceremonies, never private-key transfer.
//!
//! Possession proves control of the requested key. An independently trusted
//! authority must still approve the identity, logical device and exact grants.
//! Device identifiers are declared bindings, not hardware attestation.
use super::crypto::{CryptoError, PublicKey, Signature, Signer};
use super::policy::{Permission, PolicyState, Subject, check_role, deserialize_permissions};
use crate::{ContentId, CredentialId, DomainId, EnrollmentId, NodeId, ProjectId};
use serde::{Deserialize, Serialize};

pub const ENROLLMENT_PROFILE: u16 = 1;
pub const MAX_CHALLENGE_BYTES: usize = 512;
pub const MAX_CEREMONY_BYTES: usize = 1_024;
pub const MAX_CEREMONY_JSON_BYTES: usize = 3_072;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EnrollmentPurpose {
    FirstEnrollment,
    AdditionalDevice { existing: CredentialId },
    Rotation { previous: CredentialId },
    Recovery { previous: CredentialId },
}
impl EnrollmentPurpose {
    pub fn existing_credential(&self) -> Option<CredentialId> {
        match self {
            Self::FirstEnrollment => None,
            Self::AdditionalDevice { existing } => Some(*existing),
            Self::Rotation { previous } | Self::Recovery { previous } => Some(*previous),
        }
    }
    pub fn replaced_credential(&self) -> Option<CredentialId> {
        match self {
            Self::Rotation { previous } | Self::Recovery { previous } => Some(*previous),
            _ => None,
        }
    }
    pub fn requires_endorsement(&self) -> bool {
        matches!(self, Self::AdditionalDevice { .. } | Self::Rotation { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentChallenge {
    pub profile: u16,
    pub project: ProjectId,
    pub domain: DomainId,
    /// The independently pinned root declaration, not a self-authenticating root.
    pub anchor: ContentId,
    pub policy: ContentId,
    /// The issuing host must obtain a fresh identifier from qualified entropy.
    pub id: EnrollmentId,
    pub subject: Subject,
    pub public_key: PublicKey,
    pub device: NodeId,
    #[serde(deserialize_with = "deserialize_permissions")]
    pub permissions: Vec<Permission>,
    pub purpose: EnrollmentPurpose,
    pub issuer: CredentialId,
}
impl EnrollmentChallenge {
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, EnrollmentError> {
        if self.profile != ENROLLMENT_PROFILE || self.id.as_bytes() == &[0; 16] {
            return Err(EnrollmentError::Profile);
        }
        if self.permissions.len() > Permission::ALL.len()
            || self.permissions.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(EnrollmentError::Permissions);
        }
        check_role(self.subject, &self.permissions).map_err(|_| EnrollmentError::Role)?;
        if let Subject::Node(node) = self.subject
            && node != self.device
        {
            return Err(EnrollmentError::Device);
        }
        let mut bytes = b"bimv.enrollment.challenge-body.v1\0".to_vec();
        bytes.extend_from_slice(&self.profile.to_be_bytes());
        bytes.extend_from_slice(self.project.as_bytes());
        bytes.extend_from_slice(self.domain.as_bytes());
        bytes.extend_from_slice(self.anchor.as_bytes());
        bytes.extend_from_slice(self.policy.as_bytes());
        bytes.extend_from_slice(self.id.as_bytes());
        let (tag, subject) = match self.subject {
            Subject::User(id) => (1, *id.as_bytes()),
            Subject::Node(id) => (2, *id.as_bytes()),
            Subject::Service(id) => (3, *id.as_bytes()),
        };
        bytes.push(tag);
        bytes.extend_from_slice(&subject);
        bytes.extend_from_slice(self.public_key.as_bytes());
        bytes.extend_from_slice(self.device.as_bytes());
        bytes.push(self.permissions.len() as u8);
        bytes.extend(
            self.permissions
                .iter()
                .map(|permission| permission.wire_tag()),
        );
        bytes.push(match self.purpose {
            EnrollmentPurpose::FirstEnrollment => 1,
            EnrollmentPurpose::AdditionalDevice { .. } => 2,
            EnrollmentPurpose::Rotation { .. } => 3,
            EnrollmentPurpose::Recovery { .. } => 4,
        });
        if let Some(existing) = self.purpose.existing_credential() {
            bytes.extend_from_slice(existing.as_bytes());
        }
        bytes.extend_from_slice(self.issuer.as_bytes());
        if bytes.len() > MAX_CHALLENGE_BYTES {
            return Err(EnrollmentError::Limit);
        }
        Ok(bytes)
    }
    pub fn digest(&self) -> Result<ContentId, EnrollmentError> {
        Ok(ContentId::hash(&self.canonical_bytes()?))
    }
    /// Validate an unsigned exact challenge before authority-provider access.
    /// This is a preflight, not a signature, identity or possession attestation.
    pub fn validate_at(&self, policy: &PolicyState) -> Result<(), EnrollmentError> {
        validate_challenge_at(self, policy)?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedEnrollmentChallenge {
    pub body: EnrollmentChallenge,
    pub confirmation: ContentId,
    pub signature: Signature,
}
impl SignedEnrollmentChallenge {
    pub fn sign(
        body: EnrollmentChallenge,
        signer: &mut impl Signer,
        confirmation: ContentId,
    ) -> Result<Self, EnrollmentError> {
        let key = signer.public_key();
        if key.credential_id() != body.issuer {
            return Err(EnrollmentError::Signer);
        }
        let bytes = challenge_signing_bytes(&body, confirmation)?;
        let signature = signer.sign(&bytes)?;
        key.verify(&bytes, &signature)?;
        Ok(Self {
            body,
            confirmation,
            signature,
        })
    }
    pub fn signing_bytes(&self) -> Result<Vec<u8>, EnrollmentError> {
        challenge_signing_bytes(&self.body, self.confirmation)
    }
    /// Validate the public authority and exact lifecycle context before asking
    /// a local credential provider to unlock or prove possession. This check
    /// does not assert that the new key has supplied its possession proof.
    pub fn verify_at(&self, policy: &PolicyState) -> Result<(), EnrollmentError> {
        verify_challenge_at(self, policy)?;
        Ok(())
    }
    /// Exact bytes for an asynchronous new-key possession provider.
    pub fn possession_signing_bytes(&self) -> Result<Vec<u8>, EnrollmentError> {
        possession_bytes(self)
    }
    /// Exact bytes for the existing credential, binding the new-key proof too.
    pub fn endorsement_signing_bytes(&self, proof: &Signature) -> Result<Vec<u8>, EnrollmentError> {
        endorsement_bytes(self, proof)
    }
    pub fn id(&self) -> Result<ContentId, EnrollmentError> {
        let mut bytes = b"bimv.enrollment.signed-challenge.v1\0".to_vec();
        bytes.extend_from_slice(&self.signing_bytes()?);
        bytes.extend_from_slice(self.signature.as_bytes());
        Ok(ContentId::hash(&bytes))
    }
}
fn challenge_signing_bytes(
    body: &EnrollmentChallenge,
    confirmation: ContentId,
) -> Result<Vec<u8>, EnrollmentError> {
    let canonical = body.canonical_bytes()?;
    if ContentId::hash(&canonical) != confirmation {
        return Err(EnrollmentError::Confirmation);
    }
    let mut bytes = b"bimv.enrollment.confirmed-challenge.v1\0".to_vec();
    bytes.extend_from_slice(&(canonical.len() as u16).to_be_bytes());
    bytes.extend_from_slice(&canonical);
    bytes.extend_from_slice(confirmation.as_bytes());
    Ok(bytes)
}

/// A public new-key possession artifact, transferable without either secret.
/// It is neither an enrollment control nor a completed required endorsement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentProof {
    pub challenge: SignedEnrollmentChallenge,
    pub proof: Signature,
}
impl EnrollmentProof {
    pub fn sign(
        challenge: SignedEnrollmentChallenge,
        signer: &mut impl Signer,
    ) -> Result<Self, EnrollmentError> {
        let key = signer.public_key();
        if key != challenge.body.public_key {
            return Err(EnrollmentError::Signer);
        }
        let bytes = challenge.possession_signing_bytes()?;
        let proof = signer.sign(&bytes)?;
        key.verify(&bytes, &proof)?;
        Ok(Self { challenge, proof })
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, EnrollmentError> {
        let challenge = self.challenge.signing_bytes()?;
        let mut bytes = b"bimv.enrollment.public-proof.v1\0".to_vec();
        bytes.extend_from_slice(&(challenge.len() as u16).to_be_bytes());
        bytes.extend_from_slice(&challenge);
        bytes.extend_from_slice(self.challenge.signature.as_bytes());
        bytes.extend_from_slice(self.proof.as_bytes());
        if bytes.len() > MAX_CEREMONY_BYTES {
            return Err(EnrollmentError::Limit);
        }
        Ok(bytes)
    }
    pub fn id(&self) -> Result<ContentId, EnrollmentError> {
        Ok(ContentId::hash(&self.canonical_bytes()?))
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, EnrollmentError> {
        if bytes.len() > MAX_CEREMONY_JSON_BYTES {
            return Err(EnrollmentError::Limit);
        }
        let proof: Self = serde_json::from_slice(bytes).map_err(|_| EnrollmentError::Encoding)?;
        proof.canonical_bytes()?;
        if serde_json::to_vec(&proof).map_err(|_| EnrollmentError::Encoding)? != bytes {
            return Err(EnrollmentError::Encoding);
        }
        Ok(proof)
    }
    /// Checks the exact authorized public challenge and new-key possession,
    /// without claiming that a required old-key endorsement has occurred.
    pub fn verify_at(&self, policy: &PolicyState) -> Result<(), EnrollmentError> {
        self.canonical_bytes()?;
        verify_request_at(&self.challenge, &self.proof, policy)?;
        Ok(())
    }
    /// Executed on the existing device after receiving the public proof. All
    /// policy, authority and possession checks run before invoking its signer.
    pub fn endorse(
        self,
        policy: &PolicyState,
        signer: &mut impl Signer,
    ) -> Result<EnrollmentCeremony, EnrollmentError> {
        self.canonical_bytes()?;
        if !self.challenge.body.purpose.requires_endorsement() {
            return Err(EnrollmentError::Endorsement);
        }
        let expected = verify_request_at(&self.challenge, &self.proof, policy)?
            .ok_or(EnrollmentError::Endorsement)?;
        if signer.public_key() != expected {
            return Err(EnrollmentError::Signer);
        }
        let bytes = self.challenge.endorsement_signing_bytes(&self.proof)?;
        let signature = signer.sign(&bytes)?;
        expected.verify(&bytes, &signature)?;
        Ok(EnrollmentCeremony {
            challenge: self.challenge,
            proof: self.proof,
            endorsement: Some(signature),
        })
    }
    /// Complete FirstEnrollment or explicit Recovery without an old-key proof.
    pub fn into_ceremony(
        self,
        policy: &PolicyState,
    ) -> Result<EnrollmentCeremony, EnrollmentError> {
        self.verify_at(policy)?;
        if self.challenge.body.purpose.requires_endorsement() {
            return Err(EnrollmentError::Endorsement);
        }
        Ok(EnrollmentCeremony {
            challenge: self.challenge,
            proof: self.proof,
            endorsement: None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentCeremony {
    pub challenge: SignedEnrollmentChallenge,
    pub proof: Signature,
    pub endorsement: Option<Signature>,
}
impl EnrollmentCeremony {
    pub fn sign(
        challenge: SignedEnrollmentChallenge,
        signer: &mut impl Signer,
        endorser: Option<&mut dyn Signer>,
    ) -> Result<Self, EnrollmentError> {
        let key = signer.public_key();
        if key != challenge.body.public_key {
            return Err(EnrollmentError::Signer);
        }
        let bytes = possession_bytes(&challenge)?;
        let proof = signer.sign(&bytes)?;
        key.verify(&bytes, &proof)?;
        let endorsement = match (challenge.body.purpose.requires_endorsement(), endorser) {
            (true, Some(endorser)) => {
                let key = endorser.public_key();
                if Some(key.credential_id()) != challenge.body.purpose.existing_credential() {
                    return Err(EnrollmentError::Signer);
                }
                let bytes = endorsement_bytes(&challenge, &proof)?;
                let signature = endorser.sign(&bytes)?;
                key.verify(&bytes, &signature)?;
                Some(signature)
            }
            (false, None) => None,
            _ => return Err(EnrollmentError::Endorsement),
        };
        let ceremony = Self {
            challenge,
            proof,
            endorsement,
        };
        ceremony.canonical_bytes()?;
        Ok(ceremony)
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, EnrollmentError> {
        if self.challenge.body.purpose.requires_endorsement() != self.endorsement.is_some() {
            return Err(EnrollmentError::Endorsement);
        }
        let challenge = self.challenge.signing_bytes()?;
        let mut bytes = b"bimv.enrollment.ceremony.v1\0".to_vec();
        bytes.extend_from_slice(&(challenge.len() as u16).to_be_bytes());
        bytes.extend_from_slice(&challenge);
        bytes.extend_from_slice(self.challenge.signature.as_bytes());
        bytes.extend_from_slice(self.proof.as_bytes());
        match &self.endorsement {
            Some(signature) => {
                bytes.push(1);
                bytes.extend_from_slice(signature.as_bytes());
            }
            None => bytes.push(0),
        }
        if bytes.len() > MAX_CEREMONY_BYTES {
            return Err(EnrollmentError::Limit);
        }
        Ok(bytes)
    }
    pub fn id(&self) -> Result<ContentId, EnrollmentError> {
        Ok(ContentId::hash(&self.canonical_bytes()?))
    }
    /// Strict, allocation-bounded public JSON intake. JSON is not signed bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, EnrollmentError> {
        if bytes.len() > MAX_CEREMONY_JSON_BYTES {
            return Err(EnrollmentError::Limit);
        }
        let value: Self = serde_json::from_slice(bytes).map_err(|_| EnrollmentError::Encoding)?;
        value.canonical_bytes()?;
        if serde_json::to_vec(&value).map_err(|_| EnrollmentError::Encoding)? != bytes {
            return Err(EnrollmentError::Encoding);
        }
        Ok(value)
    }
    /// Verify at the exact pre-control checkpoint. This does not authenticate
    /// the caller's trust anchor or attest physical identity/device confinement.
    pub fn verify_at(&self, policy: &PolicyState) -> Result<(), EnrollmentError> {
        self.canonical_bytes()?;
        let endorser = verify_request_at(&self.challenge, &self.proof, policy)?;
        if let Some(signature) = &self.endorsement {
            endorser
                .ok_or(EnrollmentError::Endorsement)?
                .verify(&endorsement_bytes(&self.challenge, &self.proof)?, signature)?;
        }
        Ok(())
    }
}
fn verify_request_at(
    challenge: &SignedEnrollmentChallenge,
    proof: &Signature,
    policy: &PolicyState,
) -> Result<Option<PublicKey>, EnrollmentError> {
    let previous = verify_challenge_at(challenge, policy)?;
    challenge
        .body
        .public_key
        .verify(&possession_bytes(challenge)?, proof)?;
    Ok(previous)
}
fn verify_challenge_at(
    challenge: &SignedEnrollmentChallenge,
    policy: &PolicyState,
) -> Result<Option<PublicKey>, EnrollmentError> {
    let (authority, previous) = validate_challenge_at(&challenge.body, policy)?;
    authority.verify(&challenge.signing_bytes()?, &challenge.signature)?;
    Ok(previous)
}
fn validate_challenge_at(
    body: &EnrollmentChallenge,
    policy: &PolicyState,
) -> Result<(PublicKey, Option<PublicKey>), EnrollmentError> {
    body.canonical_bytes()?;
    if body.project != policy.project()
        || body.domain != policy.domain()
        || body.anchor != policy.anchor_head()
        || body.policy != policy.head()
    {
        return Err(EnrollmentError::Context);
    }
    if policy.enrollment_used(body.id) {
        return Err(EnrollmentError::Replay);
    }
    let authority = policy
        .control_issuer_key(body.issuer)
        .map_err(|_| EnrollmentError::Authority)?;
    if body.public_key.credential_id() == policy.root_credential()
        || policy.binding(body.public_key.credential_id()).is_some()
    {
        return Err(EnrollmentError::KeyReuse);
    }
    let previous = match body.purpose.existing_credential() {
        Some(id) => {
            let binding = policy
                .binding(id)
                .ok_or(EnrollmentError::ExistingCredential)?;
            if binding.subject != body.subject {
                return Err(EnrollmentError::Subject);
            }
            if !matches!(body.purpose, EnrollmentPurpose::Recovery { .. })
                && binding.revoked_at.is_some()
            {
                return Err(EnrollmentError::ExistingCredential);
            }
            Some(binding)
        }
        None => None,
    };
    match &body.purpose {
        EnrollmentPurpose::FirstEnrollment => {
            if policy.subject_seen(body.subject) {
                return Err(EnrollmentError::Subject);
            }
        }
        EnrollmentPurpose::AdditionalDevice { .. } => {
            if !matches!(body.subject, Subject::User(_)) {
                return Err(EnrollmentError::Subject);
            }
            if policy.device_seen(body.subject, body.device) {
                return Err(EnrollmentError::Device);
            }
        }
        EnrollmentPurpose::Rotation { .. } => {
            if previous
                .and_then(|binding| binding.device)
                .is_some_and(|device| device != body.device)
            {
                return Err(EnrollmentError::Device);
            }
        }
        EnrollmentPurpose::Recovery { .. } => {}
    }
    // A replacement cannot collide with another active credential slot.
    if policy
        .active_device_credential(body.subject, body.device)
        .is_some_and(|credential| Some(credential) != body.purpose.replaced_credential())
    {
        return Err(EnrollmentError::Device);
    }
    Ok((authority, previous.map(|binding| binding.public_key)))
}

fn possession_bytes(challenge: &SignedEnrollmentChallenge) -> Result<Vec<u8>, EnrollmentError> {
    let mut bytes = b"bimv.enrollment.possession.v1\0".to_vec();
    bytes.extend_from_slice(challenge.id()?.as_bytes());
    Ok(bytes)
}
fn endorsement_bytes(
    challenge: &SignedEnrollmentChallenge,
    proof: &Signature,
) -> Result<Vec<u8>, EnrollmentError> {
    let mut bytes = b"bimv.enrollment.existing-endorsement.v1\0".to_vec();
    bytes.extend_from_slice(challenge.id()?.as_bytes());
    bytes.extend_from_slice(proof.as_bytes());
    Ok(bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EnrollmentError {
    #[error("unsupported enrollment profile or invalid challenge identifier")]
    Profile,
    #[error("enrollment artifact exceeds its resource bound")]
    Limit,
    #[error("enrollment encoding is not canonical")]
    Encoding,
    #[error("enrollment permission order is invalid")]
    Permissions,
    #[error("enrollment permissions violate the subject role")]
    Role,
    #[error("enrollment context does not match the exact pinned policy")]
    Context,
    #[error("enrollment authority is unavailable or unauthorized")]
    Authority,
    #[error("enrollment requires exact content confirmation")]
    Confirmation,
    #[error("enrollment signer does not match the expected credential")]
    Signer,
    #[error("enrollment identifier was already consumed")]
    Replay,
    #[error("credential cannot be reused or reassigned")]
    KeyReuse,
    #[error("existing enrollment credential is unavailable or revoked")]
    ExistingCredential,
    #[error("enrollment subject or purpose is invalid")]
    Subject,
    #[error("logical enrollment device does not match its lifecycle purpose")]
    Device,
    #[error("enrollment endorsement is missing or unexpected")]
    Endorsement,
    #[error(transparent)]
    Crypto(#[from] CryptoError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        UserId,
        identity::{
            action::{
                ActionBody, EditIntent, Operation, SigningIntent, sign_action, verify_action,
            },
            crypto::MemorySigner,
            policy::{ControlChange, SignedControlRecord, TrustAnchor},
        },
    };

    fn fixture() -> (PolicyState, MemorySigner, MemorySigner, Subject, NodeId) {
        let root = MemorySigner::from_seed([1; 32]);
        let user = MemorySigner::from_seed([2; 32]);
        let state = PolicyState::new(TrustAnchor::new(
            ProjectId::from_bytes([3; 16]),
            DomainId::from_bytes([4; 16]),
            root.public_key(),
        ));
        (
            state,
            root,
            user,
            Subject::User(UserId::from_bytes([7; 16])),
            NodeId::from_bytes([8; 16]),
        )
    }
    fn challenge(
        state: &PolicyState,
        root: &mut MemorySigner,
        key: PublicKey,
        subject: Subject,
        device: NodeId,
        purpose: EnrollmentPurpose,
        nonce: u8,
    ) -> SignedEnrollmentChallenge {
        let body = EnrollmentChallenge {
            profile: ENROLLMENT_PROFILE,
            project: state.project(),
            domain: state.domain(),
            anchor: state.anchor_head(),
            policy: state.head(),
            id: EnrollmentId::from_bytes([nonce; 16]),
            subject,
            public_key: key,
            device,
            permissions: vec![Permission::Edit],
            purpose,
            issuer: root.public_key().credential_id(),
        };
        let confirmation = body.digest().unwrap();
        SignedEnrollmentChallenge::sign(body, root, confirmation).unwrap()
    }
    fn control(
        state: &PolicyState,
        root: &mut MemorySigner,
        ceremony: EnrollmentCeremony,
    ) -> SignedControlRecord {
        let body = state.prepare_control(
            ControlChange::CredentialLifecycle {
                ceremony: Box::new(ceremony),
            },
            root.public_key().credential_id(),
        );
        let confirmation = body.digest().unwrap();
        SignedControlRecord::sign_record(body, root, confirmation).unwrap()
    }
    fn first(
        state: &mut PolicyState,
        root: &mut MemorySigner,
        user: &mut MemorySigner,
        subject: Subject,
        device: NodeId,
    ) -> SignedControlRecord {
        let request = challenge(
            state,
            root,
            user.public_key(),
            subject,
            device,
            EnrollmentPurpose::FirstEnrollment,
            1,
        );
        let ceremony = EnrollmentCeremony::sign(request, user, None).unwrap();
        let signed = control(state, root, ceremony);
        state.apply(signed.clone()).unwrap();
        signed
    }
    #[test]
    fn exact_first_enrollment_is_retained_and_replayed_without_external_evidence() {
        let (mut state, mut root, mut user, subject, device) = fixture();
        let anchor = TrustAnchor::new(state.project(), state.domain(), root.public_key());
        let signed = first(&mut state, &mut root, &mut user, subject, device);
        assert!(
            signed
                .record
                .canonical_bytes()
                .unwrap()
                .starts_with(b"bimv.policy.control.v2\0")
        );
        assert!(
            signed
                .signing_bytes()
                .unwrap()
                .starts_with(b"bimv.policy.confirmed-control.v2\0")
        );
        assert_eq!(
            state
                .binding(user.public_key().credential_id())
                .unwrap()
                .device,
            Some(device)
        );
        assert!(state.enrollment_used(EnrollmentId::from_bytes([1; 16])));
        let mut replay = PolicyState::new(anchor);
        replay.apply(signed.clone()).unwrap();
        assert_eq!(state.head(), replay.head());
        assert_eq!(
            state.bindings().collect::<Vec<_>>(),
            replay.bindings().collect::<Vec<_>>()
        );
        assert!(replay.apply(signed).is_err());
    }
    #[test]
    fn challenge_and_proof_substitution_fail_without_policy_mutation() {
        let (state, mut root, mut user, subject, device) = fixture();
        let request = challenge(
            &state,
            &mut root,
            user.public_key(),
            subject,
            device,
            EnrollmentPurpose::FirstEnrollment,
            1,
        );
        let ceremony = EnrollmentCeremony::sign(request, &mut user, None).unwrap();
        for field in 0..8 {
            let mut changed = ceremony.clone();
            let body = &mut changed.challenge.body;
            match field {
                0 => body.project = ProjectId::from_bytes([9; 16]),
                1 => body.domain = DomainId::from_bytes([9; 16]),
                2 => body.anchor = ContentId::hash(b"other root"),
                3 => body.policy = ContentId::hash(b"other policy"),
                4 => body.subject = Subject::User(UserId::from_bytes([9; 16])),
                5 => body.device = NodeId::from_bytes([9; 16]),
                6 => body.permissions = vec![Permission::Administer],
                _ => body.id = EnrollmentId::from_bytes([9; 16]),
            }
            // Re-confirming the public body cannot supply the authority's signature.
            changed.challenge.confirmation = changed.challenge.body.digest().unwrap();
            let signed = control(&state, &mut root, changed);
            let mut trial = state.clone();
            assert!(trial.apply(signed).is_err());
            assert_eq!(trial.head(), state.head());
            assert_eq!(trial.bindings().count(), 0);
            assert!(!trial.enrollment_used(EnrollmentId::from_bytes([1; 16])));
        }
        let mut bad = ceremony;
        bad.proof = Signature::from_bytes([0; 64]);
        assert!(bad.verify_at(&state).is_err());
    }
    #[test]
    fn additional_device_requires_active_same_user_endorsement_and_new_slot() {
        let (mut state, mut root, mut user, subject, device) = fixture();
        first(&mut state, &mut root, &mut user, subject, device);
        let mut second = MemorySigner::from_seed([5; 32]);
        let purpose = EnrollmentPurpose::AdditionalDevice {
            existing: user.public_key().credential_id(),
        };
        let request = challenge(
            &state,
            &mut root,
            second.public_key(),
            subject,
            NodeId::from_bytes([9; 16]),
            purpose.clone(),
            2,
        );
        assert!(EnrollmentCeremony::sign(request.clone(), &mut second, None).is_err());
        let ceremony = EnrollmentCeremony::sign(request, &mut second, Some(&mut user)).unwrap();
        let signed = control(&state, &mut root, ceremony);
        state.apply(signed).unwrap();
        assert!(
            state
                .binding(user.public_key().credential_id())
                .unwrap()
                .revoked_at
                .is_none()
        );
        assert!(
            state
                .binding(second.public_key().credential_id())
                .unwrap()
                .revoked_at
                .is_none()
        );
        let mut third = MemorySigner::from_seed([6; 32]);
        let request = challenge(
            &state,
            &mut root,
            third.public_key(),
            subject,
            device,
            purpose,
            3,
        );
        let ceremony = EnrollmentCeremony::sign(request, &mut third, Some(&mut user)).unwrap();
        assert!(matches!(
            ceremony.verify_at(&state),
            Err(EnrollmentError::Device)
        ));
    }
    #[test]
    fn first_enrollment_cannot_bypass_device_linking_for_known_subject() {
        let (mut state, mut root, mut user, subject, device) = fixture();
        first(&mut state, &mut root, &mut user, subject, device);
        let mut second = MemorySigner::from_seed([5; 32]);
        let request = challenge(
            &state,
            &mut root,
            second.public_key(),
            subject,
            NodeId::from_bytes([9; 16]),
            EnrollmentPurpose::FirstEnrollment,
            2,
        );
        let ceremony = EnrollmentCeremony::sign(request, &mut second, None).unwrap();
        assert!(matches!(
            ceremony.verify_at(&state),
            Err(EnrollmentError::Subject)
        ));
    }
    #[test]
    fn rotation_atomically_retires_old_key_and_keeps_historical_signatures() {
        let (mut state, mut root, mut user, subject, device) = fixture();
        first(&mut state, &mut root, &mut user, subject, device);
        let old_policy = state.clone();
        let body = ActionBody {
            version: 1,
            profile: 1,
            project: state.project(),
            domain: state.domain(),
            id: crate::ActionId::from_bytes([11; 16]),
            actor: subject,
            credential: user.public_key().credential_id(),
            node: device,
            session: crate::SessionId::from_bytes([12; 16]),
            policy: state.head(),
            claimed_timestamp: None,
            sources: vec![],
            operation: Operation::Edit(EditIntent {
                branch: crate::BranchId::from_bytes([13; 16]),
                observed_base: ContentId::hash(b"base"),
                read_set: ContentId::hash(b"reads"),
                change_set: ContentId::hash(b"changes"),
                resource_root: ContentId::hash(b"resources"),
            }),
        };
        let historical = sign_action(body, &mut user, SigningIntent::Routine).unwrap();
        let mut next = MemorySigner::from_seed([5; 32]);
        let request = challenge(
            &state,
            &mut root,
            next.public_key(),
            subject,
            device,
            EnrollmentPurpose::Rotation {
                previous: user.public_key().credential_id(),
            },
            2,
        );
        let ceremony = EnrollmentCeremony::sign(request, &mut next, Some(&mut user)).unwrap();
        let mut damaged = ceremony.clone();
        damaged.endorsement = Some(Signature::from_bytes([0; 64]));
        let invalid = control(&state, &mut root, damaged);
        assert!(state.apply(invalid).is_err());
        assert_eq!(state.head(), old_policy.head());
        assert!(state.binding(next.public_key().credential_id()).is_none());
        let signed = control(&state, &mut root, ceremony);
        let head = state.apply(signed).unwrap();
        assert_eq!(
            state
                .binding(user.public_key().credential_id())
                .unwrap()
                .revoked_at,
            Some(head)
        );
        assert_eq!(
            state.active_device_credential(subject, device),
            Some(next.public_key().credential_id())
        );
        assert!(
            state
                .authorize(user.public_key().credential_id(), subject, Permission::Edit)
                .is_err()
        );
        verify_action(&historical, &old_policy).unwrap();
        assert!(state.extends(&old_policy));
    }
    #[test]
    fn rotation_rejects_changed_known_device_and_revoked_endorser() {
        let (mut state, mut root, mut user, subject, device) = fixture();
        first(&mut state, &mut root, &mut user, subject, device);
        let mut next = MemorySigner::from_seed([5; 32]);
        let request = challenge(
            &state,
            &mut root,
            next.public_key(),
            subject,
            NodeId::from_bytes([9; 16]),
            EnrollmentPurpose::Rotation {
                previous: user.public_key().credential_id(),
            },
            2,
        );
        let ceremony = EnrollmentCeremony::sign(request, &mut next, Some(&mut user)).unwrap();
        assert!(matches!(
            ceremony.verify_at(&state),
            Err(EnrollmentError::Device)
        ));
        let change = ControlChange::Revoke {
            credential: user.public_key().credential_id(),
        };
        let record = state.prepare_control(change, root.public_key().credential_id());
        let digest = record.digest().unwrap();
        state
            .apply(SignedControlRecord::sign_record(record, &mut root, digest).unwrap())
            .unwrap();
        let request = challenge(
            &state,
            &mut root,
            next.public_key(),
            subject,
            device,
            EnrollmentPurpose::Rotation {
                previous: user.public_key().credential_id(),
            },
            3,
        );
        let ceremony = EnrollmentCeremony::sign(request, &mut next, Some(&mut user)).unwrap();
        assert!(matches!(
            ceremony.verify_at(&state),
            Err(EnrollmentError::ExistingCredential)
        ));
    }
    #[test]
    fn recovery_does_not_rewrite_prior_revocation_or_remove_another_device_slot() {
        let (mut state, mut root, mut user, subject, device) = fixture();
        first(&mut state, &mut root, &mut user, subject, device);
        let old = user.public_key().credential_id();
        let mut replacement = MemorySigner::from_seed([5; 32]);
        let request = challenge(
            &state,
            &mut root,
            replacement.public_key(),
            subject,
            device,
            EnrollmentPurpose::Rotation { previous: old },
            2,
        );
        let ceremony =
            EnrollmentCeremony::sign(request, &mut replacement, Some(&mut user)).unwrap();
        let signed = control(&state, &mut root, ceremony);
        let revoked_at = state.apply(signed).unwrap();
        let mut recovered = MemorySigner::from_seed([6; 32]);
        let new_device = NodeId::from_bytes([9; 16]);
        let request = challenge(
            &state,
            &mut root,
            recovered.public_key(),
            subject,
            new_device,
            EnrollmentPurpose::Recovery { previous: old },
            3,
        );
        assert!(
            EnrollmentCeremony::sign(request.clone(), &mut recovered, Some(&mut user)).is_err()
        );
        let ceremony = EnrollmentCeremony::sign(request, &mut recovered, None).unwrap();
        let signed = control(&state, &mut root, ceremony);
        state.apply(signed).unwrap();
        assert_eq!(state.binding(old).unwrap().revoked_at, Some(revoked_at));
        assert_eq!(
            state.active_device_credential(subject, device),
            Some(replacement.public_key().credential_id())
        );
        assert_eq!(
            state.active_device_credential(subject, new_device),
            Some(recovered.public_key().credential_id())
        );
    }
    #[test]
    fn consumed_challenge_id_cannot_be_reissued_for_fresh_key_at_new_checkpoint() {
        let (mut state, mut root, mut user, subject, device) = fixture();
        first(&mut state, &mut root, &mut user, subject, device);
        let mut second = MemorySigner::from_seed([5; 32]);
        let request = challenge(
            &state,
            &mut root,
            second.public_key(),
            subject,
            device,
            EnrollmentPurpose::Rotation {
                previous: user.public_key().credential_id(),
            },
            1,
        );
        let ceremony = EnrollmentCeremony::sign(request, &mut second, Some(&mut user)).unwrap();
        assert!(matches!(
            ceremony.verify_at(&state),
            Err(EnrollmentError::Replay)
        ));
    }
    #[test]
    fn public_intake_is_bounded_strict_and_maximum_control_fits_native_json_cap() {
        let (mut state, mut root, mut user, subject, device) = fixture();
        first(&mut state, &mut root, &mut user, subject, device);
        let mut next = MemorySigner::from_seed([5; 32]);
        let mut body = challenge(
            &state,
            &mut root,
            next.public_key(),
            subject,
            device,
            EnrollmentPurpose::Rotation {
                previous: user.public_key().credential_id(),
            },
            2,
        )
        .body;
        body.permissions = Permission::ALL.to_vec();
        let digest = body.digest().unwrap();
        let challenge = SignedEnrollmentChallenge::sign(body, &mut root, digest).unwrap();
        let ceremony = EnrollmentCeremony::sign(challenge, &mut next, Some(&mut user)).unwrap();
        let encoded = serde_json::to_vec(&ceremony).unwrap();
        assert!(encoded.len() <= MAX_CEREMONY_JSON_BYTES);
        assert_eq!(EnrollmentCeremony::decode(&encoded).unwrap(), ceremony);
        let signed = control(&state, &mut root, ceremony.clone());
        assert!(
            signed.record.canonical_bytes().unwrap().len()
                <= super::super::policy::MAX_LIFECYCLE_CONTROL_BYTES
        );
        assert!(serde_json::to_vec(&signed).unwrap().len() <= 4096);
        eprintln!(
            "maximum lifecycle control canonical={} JSON={} ceremonyJSON={}",
            signed.record.canonical_bytes().unwrap().len(),
            serde_json::to_vec(&signed).unwrap().len(),
            encoded.len()
        );
        assert!(EnrollmentCeremony::decode(&vec![b' '; MAX_CEREMONY_JSON_BYTES + 1]).is_err());
        let mut trailing = encoded.clone();
        trailing.push(b' ');
        assert!(EnrollmentCeremony::decode(&trailing).is_err());
        let mut malformed = serde_json::to_value(ceremony).unwrap();
        malformed["challenge"]["body"]["permissions"] = serde_json::json!(["edit", "edit"]);
        assert!(serde_json::from_value::<EnrollmentCeremony>(malformed).is_err());
    }
    #[test]
    fn legacy_binding_stays_device_unknown_and_cannot_be_reenrolled_as_first() {
        let (mut state, mut root, user, subject, device) = fixture();
        let record = state.prepare_control(
            ControlChange::Enroll {
                subject,
                public_key: user.public_key(),
                permissions: vec![Permission::Edit],
            },
            root.public_key().credential_id(),
        );
        assert!(
            record
                .canonical_bytes()
                .unwrap()
                .starts_with(b"bimv.policy.control.v1\0")
        );
        assert!(record.canonical_bytes().unwrap().len() <= 512);
        let digest = record.digest().unwrap();
        state
            .apply(SignedControlRecord::sign_record(record, &mut root, digest).unwrap())
            .unwrap();
        assert_eq!(
            state
                .binding(user.public_key().credential_id())
                .unwrap()
                .device,
            None
        );
        let mut next = MemorySigner::from_seed([5; 32]);
        let request = challenge(
            &state,
            &mut root,
            next.public_key(),
            subject,
            device,
            EnrollmentPurpose::FirstEnrollment,
            2,
        );
        let ceremony = EnrollmentCeremony::sign(request, &mut next, None).unwrap();
        assert!(ceremony.verify_at(&state).is_err());
    }
    #[test]
    fn independent_first_enrollment_canonical_and_ed25519_vectors() {
        let (state, mut root, mut user, subject, device) = fixture();
        let signed = challenge(
            &state,
            &mut root,
            user.public_key(),
            subject,
            device,
            EnrollmentPurpose::FirstEnrollment,
            1,
        );
        // Independently assembled fixed-width bytes and Ed25519 signatures.
        assert_eq!(signed.body.canonical_bytes().unwrap().len(), 248);
        assert_eq!(
            signed.body.digest().unwrap().to_string(),
            "3dd48e657149f7028ed4a5e9e3e36fc8c5062e0bbd20f1e61d95ea459fd5b8ce"
        );
        assert_eq!(
            signed.id().unwrap().to_string(),
            "d32daa3316728e2e9a69ad39fe83d1de8cca3e119485a8c9baa716c45c54a1fd"
        );
        let ceremony = EnrollmentCeremony::sign(signed, &mut user, None).unwrap();
        assert_eq!(
            ceremony.proof.to_string(),
            "24883260e69d783b4aae136cc2aab9170468e63df651ca5db941244948a64413ca1356af711552970dabdcf93306d71ffd5ab916eb4d9b87ad1548f4f6e92e00"
        );
        assert_eq!(ceremony.canonical_bytes().unwrap().len(), 480);
        assert_eq!(
            ceremony.id().unwrap().to_string(),
            "be8a99df59736a6d57401b1c1c7b80058d67b2b5559ec5d46bd5a1f4c167e455"
        );
        let signed = control(&state, &mut root, ceremony);
        assert_eq!(signed.record.canonical_bytes().unwrap().len(), 610);
        assert_eq!(
            signed.record.digest().unwrap().to_string(),
            "6a157b9159f633f5a46058a4abc25fa2bf1125cf6a331cc661d72f5d426abdbe"
        );
        assert_eq!(
            signed.id().unwrap().to_string(),
            "951319b7021c00180e2bd2084b86679237dbe7792af1ea0954d833da39bfeb72"
        );
    }
    #[test]
    fn unauthorized_challenge_and_different_final_issuer_are_rejected() {
        let (mut state, mut root, mut user, subject, device) = fixture();
        first(&mut state, &mut root, &mut user, subject, device);
        let mut next = MemorySigner::from_seed([5; 32]);
        let other = Subject::User(UserId::from_bytes([9; 16]));
        let signed = challenge(
            &state,
            &mut user,
            next.public_key(),
            other,
            device,
            EnrollmentPurpose::FirstEnrollment,
            2,
        );
        let ceremony = EnrollmentCeremony::sign(signed, &mut next, None).unwrap();
        assert!(matches!(
            ceremony.verify_at(&state),
            Err(EnrollmentError::Authority)
        ));
        let record = state.prepare_control(
            ControlChange::SetPermissions {
                credential: user.public_key().credential_id(),
                permissions: vec![Permission::Edit, Permission::Administer],
            },
            root.public_key().credential_id(),
        );
        let digest = record.digest().unwrap();
        state
            .apply(SignedControlRecord::sign_record(record, &mut root, digest).unwrap())
            .unwrap();
        let signed = challenge(
            &state,
            &mut user,
            next.public_key(),
            other,
            device,
            EnrollmentPurpose::FirstEnrollment,
            3,
        );
        let ceremony = EnrollmentCeremony::sign(signed, &mut next, None).unwrap();
        ceremony.verify_at(&state).unwrap();
        let wrong_issuer = control(&state, &mut root, ceremony.clone());
        let before = state.head();
        assert!(state.apply(wrong_issuer).is_err());
        assert_eq!(state.head(), before);
        let record = state.prepare_control(
            ControlChange::CredentialLifecycle {
                ceremony: Box::new(ceremony),
            },
            user.public_key().credential_id(),
        );
        let digest = record.digest().unwrap();
        state
            .apply(SignedControlRecord::sign_record(record, &mut user, digest).unwrap())
            .unwrap();
        assert_eq!(
            state
                .binding(next.public_key().credential_id())
                .unwrap()
                .subject,
            other
        );
    }
    #[test]
    fn recovery_requires_same_subject_and_can_retire_an_active_key_without_old_proof() {
        let (mut state, mut root, mut user, subject, device) = fixture();
        first(&mut state, &mut root, &mut user, subject, device);
        let old = user.public_key().credential_id();
        let mut next = MemorySigner::from_seed([5; 32]);
        let signed = challenge(
            &state,
            &mut root,
            next.public_key(),
            Subject::User(UserId::from_bytes([9; 16])),
            device,
            EnrollmentPurpose::Recovery { previous: old },
            2,
        );
        let ceremony = EnrollmentCeremony::sign(signed, &mut next, None).unwrap();
        assert!(matches!(
            ceremony.verify_at(&state),
            Err(EnrollmentError::Subject)
        ));
        let signed = challenge(
            &state,
            &mut root,
            next.public_key(),
            subject,
            device,
            EnrollmentPurpose::Recovery { previous: old },
            3,
        );
        let ceremony = EnrollmentCeremony::sign(signed, &mut next, None).unwrap();
        let signed = control(&state, &mut root, ceremony);
        let head = state.apply(signed).unwrap();
        assert_eq!(state.binding(old).unwrap().revoked_at, Some(head));
        assert_eq!(
            state.active_device_credential(subject, device),
            Some(next.public_key().credential_id())
        );
    }
    #[test]
    fn node_ceremony_cannot_claim_user_permissions_or_an_unrelated_device() {
        let (state, mut root, user, _, device) = fixture();
        let mut body = challenge(
            &state,
            &mut root,
            user.public_key(),
            Subject::User(UserId::from_bytes([9; 16])),
            device,
            EnrollmentPurpose::FirstEnrollment,
            1,
        )
        .body;
        body.subject = Subject::Node(device);
        assert!(matches!(body.canonical_bytes(), Err(EnrollmentError::Role)));
        body.permissions = vec![Permission::Compute];
        body.device = NodeId::from_bytes([9; 16]);
        assert!(matches!(
            body.canonical_bytes(),
            Err(EnrollmentError::Device)
        ));
        body.device = device;
        body.canonical_bytes().unwrap();
    }
    #[test]
    fn stale_policy_and_faulty_provider_outputs_never_complete_enrollment() {
        struct Faulty(PublicKey);
        impl Signer for Faulty {
            fn public_key(&self) -> PublicKey {
                self.0
            }
            fn sign(&mut self, _: &[u8]) -> Result<Signature, CryptoError> {
                Ok(Signature::from_bytes([0; 64]))
            }
        }
        let (mut state, mut root, mut user, subject, device) = fixture();
        let request = challenge(
            &state,
            &mut root,
            user.public_key(),
            subject,
            device,
            EnrollmentPurpose::FirstEnrollment,
            1,
        );
        let mut faulty = Faulty(root.public_key());
        let body = request.body.clone();
        let digest = body.digest().unwrap();
        assert!(SignedEnrollmentChallenge::sign(body, &mut faulty, digest).is_err());
        assert!(
            EnrollmentCeremony::sign(request.clone(), &mut Faulty(user.public_key()), None)
                .is_err()
        );
        let stale = EnrollmentCeremony::sign(request, &mut user, None).unwrap();
        let another = MemorySigner::from_seed([5; 32]);
        let record = state.prepare_control(
            ControlChange::Enroll {
                subject: Subject::User(UserId::from_bytes([9; 16])),
                public_key: another.public_key(),
                permissions: vec![Permission::Edit],
            },
            root.public_key().credential_id(),
        );
        let digest = record.digest().unwrap();
        state
            .apply(SignedControlRecord::sign_record(record, &mut root, digest).unwrap())
            .unwrap();
        assert!(matches!(
            stale.verify_at(&state),
            Err(EnrollmentError::Context)
        ));
    }
    #[test]
    fn every_lifecycle_purpose_fits_existing_native_control_json_bound() {
        let (mut state, mut root, mut user, subject, device) = fixture();
        first(&mut state, &mut root, &mut user, subject, device);
        let previous = user.public_key().credential_id();
        let mut maxima = (0, 0, 0);
        for purpose in [
            EnrollmentPurpose::FirstEnrollment,
            EnrollmentPurpose::AdditionalDevice { existing: previous },
            EnrollmentPurpose::Rotation { previous },
            EnrollmentPurpose::Recovery { previous },
        ] {
            let mut next = MemorySigner::from_seed([5; 32]);
            let mut body = challenge(
                &state,
                &mut root,
                next.public_key(),
                subject,
                device,
                purpose.clone(),
                2,
            )
            .body;
            body.permissions = Permission::ALL.to_vec();
            let digest = body.digest().unwrap();
            let signed = SignedEnrollmentChallenge::sign(body, &mut root, digest).unwrap();
            let endorser = if purpose.requires_endorsement() {
                Some(&mut user as &mut dyn Signer)
            } else {
                None
            };
            let ceremony = EnrollmentCeremony::sign(signed, &mut next, endorser).unwrap();
            let ceremony_json = serde_json::to_vec(&ceremony).unwrap().len();
            let signed = control(&state, &mut root, ceremony);
            let canonical = signed.record.canonical_bytes().unwrap().len();
            let json = serde_json::to_vec(&signed).unwrap().len();
            maxima = (
                maxima.0.max(canonical),
                maxima.1.max(json),
                maxima.2.max(ceremony_json),
            );
            assert!(canonical <= super::super::policy::MAX_LIFECYCLE_CONTROL_BYTES);
            assert!(json <= 4096);
            assert!(ceremony_json <= MAX_CEREMONY_JSON_BYTES);
        }
        assert_eq!(maxima, (716, 1877, 1331));
    }
    #[test]
    fn public_proof_links_separate_devices_without_moving_private_keys() {
        let (mut state, mut root, mut old, subject, device) = fixture();
        first(&mut state, &mut root, &mut old, subject, device);
        let record = state.prepare_control(
            ControlChange::RequireCredentialProofs,
            root.public_key().credential_id(),
        );
        let digest = record.digest().unwrap();
        state
            .apply(SignedControlRecord::sign_record(record, &mut root, digest).unwrap())
            .unwrap();
        let new_device = NodeId::from_bytes([9; 16]);
        let new_key;
        // Only the public artifact leaves the new-device scope.
        let transport = {
            let mut new = MemorySigner::from_seed([5; 32]);
            new_key = new.public_key();
            let signed = challenge(
                &state,
                &mut root,
                new_key,
                subject,
                new_device,
                EnrollmentPurpose::AdditionalDevice {
                    existing: old.public_key().credential_id(),
                },
                2,
            );
            let proof = EnrollmentProof::sign(signed, &mut new).unwrap();
            serde_json::to_vec(&proof).unwrap()
        };
        let received = EnrollmentProof::decode(&transport).unwrap();
        received.verify_at(&state).unwrap();
        assert!(received.clone().into_ceremony(&state).is_err());
        let incomplete = EnrollmentCeremony {
            challenge: received.challenge.clone(),
            proof: received.proof,
            endorsement: None,
        };
        assert!(incomplete.verify_at(&state).is_err());
        let complete = received.endorse(&state, &mut old).unwrap();
        complete.verify_at(&state).unwrap();
        let transferred =
            EnrollmentCeremony::decode(&serde_json::to_vec(&complete).unwrap()).unwrap();
        let record = control(&state, &mut root, transferred);
        state.apply(record).unwrap();
        assert_eq!(
            state.binding(new_key.credential_id()).unwrap().device,
            Some(new_device)
        );
        assert!(
            state
                .binding(old.public_key().credential_id())
                .unwrap()
                .revoked_at
                .is_none()
        );
    }
    #[test]
    fn endorsement_never_invokes_old_provider_for_invalid_public_proof() {
        struct Count {
            inner: MemorySigner,
            calls: usize,
        }
        impl Signer for Count {
            fn public_key(&self) -> PublicKey {
                self.inner.public_key()
            }
            fn sign(&mut self, bytes: &[u8]) -> Result<Signature, CryptoError> {
                self.calls += 1;
                self.inner.sign(bytes)
            }
        }
        let (mut state, mut root, mut old, subject, device) = fixture();
        first(&mut state, &mut root, &mut old, subject, device);
        let mut new = MemorySigner::from_seed([5; 32]);
        let challenge = challenge(
            &state,
            &mut root,
            new.public_key(),
            subject,
            NodeId::from_bytes([9; 16]),
            EnrollmentPurpose::AdditionalDevice {
                existing: old.public_key().credential_id(),
            },
            2,
        );
        let proof = EnrollmentProof::sign(challenge, &mut new).unwrap();
        let mut counter = Count {
            inner: old,
            calls: 0,
        };
        for mode in 0..4 {
            let mut invalid = proof.clone();
            match mode {
                0 => invalid.proof = Signature::from_bytes([0; 64]),
                1 => invalid.challenge.signature = Signature::from_bytes([0; 64]),
                2 => invalid.challenge.body.policy = ContentId::hash(b"other checkpoint"),
                _ => invalid.challenge.body.subject = Subject::User(UserId::from_bytes([11; 16])),
            }
            assert!(invalid.endorse(&state, &mut counter).is_err());
            assert_eq!(counter.calls, 0);
        }
        let mut wrong = Count {
            inner: MemorySigner::from_seed([6; 32]),
            calls: 0,
        };
        assert!(proof.clone().endorse(&state, &mut wrong).is_err());
        assert_eq!(wrong.calls, 0);
        proof.endorse(&state, &mut counter).unwrap();
        assert_eq!(counter.calls, 1);
    }
    #[test]
    fn first_enrollment_public_proof_completes_without_existing_key_under_signed_mode() {
        let (mut state, mut root, mut user, subject, device) = fixture();
        let record = state.prepare_control(
            ControlChange::RequireCredentialProofs,
            root.public_key().credential_id(),
        );
        let digest = record.digest().unwrap();
        state
            .apply(SignedControlRecord::sign_record(record, &mut root, digest).unwrap())
            .unwrap();
        let request = challenge(
            &state,
            &mut root,
            user.public_key(),
            subject,
            device,
            EnrollmentPurpose::FirstEnrollment,
            1,
        );
        let proof = EnrollmentProof::sign(request, &mut user).unwrap();
        let transport = serde_json::to_vec(&proof).unwrap();
        let received = EnrollmentProof::decode(&transport).unwrap();
        assert!(received.clone().endorse(&state, &mut root).is_err());
        let complete = received.into_ceremony(&state).unwrap();
        let record = control(&state, &mut root, complete);
        state.apply(record).unwrap();
        assert!(state.credential_proofs_required());
        assert_eq!(
            state
                .binding(user.public_key().credential_id())
                .unwrap()
                .device,
            Some(device)
        );
        let mut trailing = transport;
        trailing.push(b' ');
        assert!(EnrollmentProof::decode(&trailing).is_err());
        assert!(EnrollmentProof::decode(&vec![b' '; MAX_CEREMONY_JSON_BYTES + 1]).is_err());
    }
    #[test]
    fn public_challenge_can_be_validated_before_any_possession_provider_is_available() {
        let (state, mut root, user, subject, device) = fixture();
        let request = challenge(
            &state,
            &mut root,
            user.public_key(),
            subject,
            device,
            EnrollmentPurpose::FirstEnrollment,
            1,
        );
        request.verify_at(&state).unwrap();
        request.body.validate_at(&state).unwrap();
        let mut unsigned_invalid = request.body.clone();
        unsigned_invalid.issuer = user.public_key().credential_id();
        assert!(unsigned_invalid.validate_at(&state).is_err());
        unsigned_invalid = request.body.clone();
        unsigned_invalid.policy = ContentId::hash(b"stale unsigned challenge");
        assert!(unsigned_invalid.validate_at(&state).is_err());
        let mut forged = request.clone();
        forged.signature = Signature::from_bytes([0; 64]);
        assert!(forged.verify_at(&state).is_err());
        let mut wrong = request;
        wrong.body.device = NodeId::from_bytes([9; 16]);
        assert!(wrong.verify_at(&state).is_err());
        // No new-key signing capability is needed to reject the public input.
    }
}
