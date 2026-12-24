// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Caller-pinned trust and signed permission control sequences.
//!
//! These experimental records verify a local policy history. They do not prove
//! shared-quorum admission, trusted wall-clock time, or receipt by offline peers.
use super::crypto::{CryptoError, PublicKey, Signature, Signer};
use super::enrollment::{EnrollmentCeremony, EnrollmentError};
use crate::{
    ContentId, CredentialId, DomainId, EnrollmentId, NodeId, ProjectId, ServiceId, UserId,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

/// Hard bounds for this experimental policy profile; action history is separate.
pub const MAX_CONTROL_RECORDS: usize = 65_536;
pub const MAX_CONTROL_BYTES: usize = 512;
/// Embedded lifecycle evidence uses separate version-2 domains and bounds.
pub const MAX_LIFECYCLE_CONTROL_BYTES: usize = 1_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Subject {
    User(UserId),
    Node(NodeId),
    Service(ServiceId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Permission {
    Edit = 1,
    Merge = 2,
    Approve = 3,
    Comment = 4,
    Deliver = 5,
    Administer = 6,
    Publish = 7,
    Import = 8,
    Rebase = 9,
    Compute = 10,
    Connect = 11,
}

impl Permission {
    pub const ALL: [Self; 11] = [
        Self::Edit,
        Self::Merge,
        Self::Approve,
        Self::Comment,
        Self::Deliver,
        Self::Administer,
        Self::Publish,
        Self::Import,
        Self::Rebase,
        Self::Compute,
        Self::Connect,
    ];

    pub const fn wire_tag(self) -> u8 {
        self as u8
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Authorization {
    pub public_key: PublicKey,
    pub subject: Subject,
    pub known_policy: ContentId,
}

/// Trust is an explicit application input, never an imported policy assertion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustAnchor {
    project: ProjectId,
    domain: DomainId,
    root: PublicKey,
}

impl TrustAnchor {
    pub fn new(project: ProjectId, domain: DomainId, root: PublicKey) -> Self {
        Self {
            project,
            domain,
            root,
        }
    }

    pub fn project(&self) -> ProjectId {
        self.project
    }
    pub fn domain(&self) -> DomainId {
        self.domain
    }
    pub fn root(&self) -> &PublicKey {
        &self.root
    }

    pub fn head(&self) -> ContentId {
        let mut bytes = b"bimv.policy.anchor.v1\0".to_vec();
        bytes.extend_from_slice(self.project.as_bytes());
        bytes.extend_from_slice(self.domain.as_bytes());
        bytes.extend_from_slice(self.root.as_bytes());
        ContentId::hash(&bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlChange {
    /// Signed one-way activation; historical legacy enrollments remain valid.
    RequireCredentialProofs,
    CredentialLifecycle {
        ceremony: Box<EnrollmentCeremony>,
    },
    Enroll {
        subject: Subject,
        public_key: PublicKey,
        #[serde(deserialize_with = "deserialize_permissions")]
        permissions: Vec<Permission>,
    },
    Revoke {
        credential: CredentialId,
    },
    SetPermissions {
        credential: CredentialId,
        #[serde(deserialize_with = "deserialize_permissions")]
        permissions: Vec<Permission>,
    },
}

impl ControlChange {
    pub fn requires_credential_profile(&self) -> bool {
        matches!(
            self,
            Self::CredentialLifecycle { .. } | Self::RequireCredentialProofs
        )
    }
}

pub(crate) fn deserialize_permissions<'de, D>(deserializer: D) -> Result<Vec<Permission>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = Vec<Permission>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("at most eleven permissions in ascending wire-tag order")
        }
        fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut permissions = Vec::new();
            while let Some(permission) = sequence.next_element::<Permission>()? {
                if permissions.len() == Permission::ALL.len()
                    || permissions.last().is_some_and(|last| *last >= permission)
                {
                    return Err(serde::de::Error::custom("invalid bounded permission order"));
                }
                permissions.push(permission);
            }
            Ok(permissions)
        }
    }
    deserializer.deserialize_seq(Visitor)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlRecord {
    pub project: ProjectId,
    pub domain: DomainId,
    pub sequence: u64,
    pub previous: ContentId,
    pub issuer: CredentialId,
    pub change: ControlChange,
}

impl ControlRecord {
    /// Content presented to the confirmation provider before control signing.
    pub fn digest(&self) -> Result<ContentId, PolicyError> {
        Ok(ContentId::hash(&self.canonical_bytes()?))
    }

    /// Exact control-body encoding. JSON is only a transport representation.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, PolicyError> {
        let mut bytes = if self.change.requires_credential_profile() {
            b"bimv.policy.control.v2\0".to_vec()
        } else {
            b"bimv.policy.control.v1\0".to_vec()
        };
        bytes.extend_from_slice(self.project.as_bytes());
        bytes.extend_from_slice(self.domain.as_bytes());
        bytes.extend_from_slice(&self.sequence.to_be_bytes());
        bytes.extend_from_slice(self.previous.as_bytes());
        bytes.extend_from_slice(self.issuer.as_bytes());
        match &self.change {
            ControlChange::RequireCredentialProofs => bytes.push(5),
            ControlChange::CredentialLifecycle { ceremony } => {
                bytes.push(4);
                let canonical = ceremony.canonical_bytes()?;
                bytes.extend_from_slice(&(canonical.len() as u16).to_be_bytes());
                bytes.extend_from_slice(&canonical);
            }
            ControlChange::Enroll {
                subject,
                public_key,
                permissions,
            } => {
                bytes.push(1);
                match subject {
                    Subject::User(id) => {
                        bytes.push(1);
                        bytes.extend_from_slice(id.as_bytes());
                    }
                    Subject::Node(id) => {
                        bytes.push(2);
                        bytes.extend_from_slice(id.as_bytes());
                    }
                    Subject::Service(id) => {
                        bytes.push(3);
                        bytes.extend_from_slice(id.as_bytes());
                    }
                }
                bytes.extend_from_slice(public_key.as_bytes());
                append_permissions(&mut bytes, permissions)?;
            }
            ControlChange::Revoke { credential } => {
                bytes.push(2);
                bytes.extend_from_slice(credential.as_bytes());
            }
            ControlChange::SetPermissions {
                credential,
                permissions,
            } => {
                bytes.push(3);
                bytes.extend_from_slice(credential.as_bytes());
                append_permissions(&mut bytes, permissions)?;
            }
        }
        let limit = if self.change.requires_credential_profile() {
            MAX_LIFECYCLE_CONTROL_BYTES
        } else {
            MAX_CONTROL_BYTES
        };
        if bytes.len() > limit {
            return Err(PolicyError::Limit);
        }
        Ok(bytes)
    }
}

fn append_permissions(bytes: &mut Vec<u8>, permissions: &[Permission]) -> Result<(), PolicyError> {
    if permissions.len() > Permission::ALL.len()
        || permissions.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(PolicyError::Permissions);
    }
    bytes.push(permissions.len() as u8);
    bytes.extend(permissions.iter().map(|permission| permission.wire_tag()));
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedControlRecord {
    pub record: ControlRecord,
    pub confirmation: ContentId,
    pub signature: Signature,
}

impl SignedControlRecord {
    /// The confirmation binds exact content; it cannot establish human presence
    /// or the trustworthiness of the interface that presented that content.
    pub fn sign(
        project: ProjectId,
        domain: DomainId,
        sequence: u64,
        previous: ContentId,
        change: ControlChange,
        signer: &mut impl Signer,
        confirmation: ContentId,
    ) -> Result<Self, PolicyError> {
        let record = ControlRecord {
            project,
            domain,
            sequence,
            previous,
            issuer: signer.public_key().credential_id(),
            change,
        };
        Self::sign_record(record, signer, confirmation)
    }

    pub fn sign_record(
        record: ControlRecord,
        signer: &mut impl Signer,
        confirmation: ContentId,
    ) -> Result<Self, PolicyError> {
        let public_key = signer.public_key();
        if record.issuer != public_key.credential_id() {
            return Err(PolicyError::Signer);
        }
        let bytes = confirmed_control_bytes(&record, confirmation)?;
        let signature = signer.sign(&bytes)?;
        public_key.verify(&bytes, &signature)?;
        Ok(Self {
            record,
            confirmation,
            signature,
        })
    }

    pub fn signing_bytes(&self) -> Result<Vec<u8>, PolicyError> {
        confirmed_control_bytes(&self.record, self.confirmation)
    }

    pub fn id(&self) -> Result<ContentId, PolicyError> {
        let mut bytes = if self.record.change.requires_credential_profile() {
            b"bimv.policy.signed-control.v2\0".to_vec()
        } else {
            b"bimv.policy.signed-control.v1\0".to_vec()
        };
        bytes.extend_from_slice(&self.signing_bytes()?);
        bytes.extend_from_slice(self.signature.as_bytes());
        Ok(ContentId::hash(&bytes))
    }
}

fn confirmed_control_bytes(
    record: &ControlRecord,
    confirmation: ContentId,
) -> Result<Vec<u8>, PolicyError> {
    if record.digest()? != confirmation {
        return Err(PolicyError::Confirmation);
    }
    let body = record.canonical_bytes()?;
    let mut bytes = if record.change.requires_credential_profile() {
        b"bimv.policy.confirmed-control.v2\0".to_vec()
    } else {
        b"bimv.policy.confirmed-control.v1\0".to_vec()
    };
    bytes.extend_from_slice(&(body.len() as u16).to_be_bytes());
    bytes.extend_from_slice(&body);
    bytes.extend_from_slice(confirmation.as_bytes());
    Ok(bytes)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialBinding {
    pub subject: Subject,
    /// A lifecycle-attested logical device; legacy attestations remain unknown.
    pub device: Option<NodeId>,
    pub public_key: PublicKey,
    pub permissions: Vec<Permission>,
    pub enrolled_at: ContentId,
    pub revoked_at: Option<ContentId>,
}

/// Construct only from an explicit anchor and verified control records.
/// Cloning retains an independent historical snapshot for signature attribution.
#[derive(Clone, Debug)]
pub struct PolicyState {
    anchor: TrustAnchor,
    head: ContentId,
    records: Vec<SignedControlRecord>,
    bindings: BTreeMap<CredentialId, CredentialBinding>,
    enrollments: BTreeSet<EnrollmentId>,
    subjects: BTreeSet<Subject>,
    devices: BTreeSet<(Subject, NodeId)>,
    active_devices: BTreeMap<(Subject, NodeId), CredentialId>,
    credential_proofs_required: bool,
}

#[derive(Debug, Error)]
pub enum PolicyError {
    #[error("policy record exceeds the supported resource bound")]
    Limit,
    #[error("permission list must be bounded, unique, and ordered by wire tag")]
    Permissions,
    #[error("policy project or domain does not match the pinned trust anchor")]
    Context,
    #[error("policy sequence or previous head does not extend this policy")]
    Chain,
    #[error("credential is not enrolled")]
    UnknownCredential,
    #[error("credential has been revoked")]
    Revoked,
    #[error("credential subject does not match the requested actor")]
    Subject,
    #[error("credential lacks the required permission")]
    Denied,
    #[error("control issuer must be the pinned root or an active user administrator")]
    Issuer,
    #[error("credential keys cannot be reused, reassigned, or enrolled as the root")]
    KeyReuse,
    #[error("permissions violate the subject role profile")]
    Role,
    #[error("control signing requires confirmation of the exact control body digest")]
    Confirmation,
    #[error("control issuer does not match the signing provider credential")]
    Signer,
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    #[error(transparent)]
    Enrollment(#[from] EnrollmentError),
    #[error("signed credential proof mode is already active")]
    ProofModeActive,
    #[error("legacy enrollment is forbidden after signed proof-mode activation")]
    ProofsRequired,
}

impl PolicyState {
    pub fn new(anchor: TrustAnchor) -> Self {
        Self {
            head: anchor.head(),
            anchor,
            records: Vec::new(),
            bindings: BTreeMap::new(),
            enrollments: BTreeSet::new(),
            subjects: BTreeSet::new(),
            devices: BTreeSet::new(),
            active_devices: BTreeMap::new(),
            credential_proofs_required: false,
        }
    }

    pub fn project(&self) -> ProjectId {
        self.anchor.project
    }
    pub fn domain(&self) -> DomainId {
        self.anchor.domain
    }
    pub fn head(&self) -> ContentId {
        self.head
    }
    pub fn records(&self) -> &[SignedControlRecord] {
        &self.records
    }
    pub const fn credential_proofs_required(&self) -> bool {
        self.credential_proofs_required
    }
    pub fn anchor_head(&self) -> ContentId {
        self.anchor.head()
    }
    pub fn root_credential(&self) -> CredentialId {
        self.anchor.root.credential_id()
    }
    pub fn bindings(&self) -> impl Iterator<Item = (CredentialId, &CredentialBinding)> {
        self.bindings
            .iter()
            .map(|(credential, binding)| (*credential, binding))
    }
    pub fn enrollment_used(&self, id: EnrollmentId) -> bool {
        self.enrollments.contains(&id)
    }
    pub fn subject_seen(&self, subject: Subject) -> bool {
        self.subjects.contains(&subject)
    }
    pub fn device_seen(&self, subject: Subject, device: NodeId) -> bool {
        self.devices.contains(&(subject, device))
    }
    pub fn active_device_credential(
        &self,
        subject: Subject,
        device: NodeId,
    ) -> Option<CredentialId> {
        self.active_devices.get(&(subject, device)).copied()
    }
    /// Resolve a root or active user administrator under this exact checkpoint.
    pub fn control_issuer_key(&self, issuer: CredentialId) -> Result<PublicKey, PolicyError> {
        if issuer == self.root_credential() {
            return Ok(self.anchor.root);
        }
        let binding = self.bindings.get(&issuer).ok_or(PolicyError::Issuer)?;
        if binding.revoked_at.is_some()
            || !matches!(binding.subject, Subject::User(_))
            || !binding.permissions.contains(&Permission::Administer)
        {
            return Err(PolicyError::Issuer);
        }
        Ok(binding.public_key)
    }
    /// Whether this verified state retains the earlier state's exact control
    /// lineage. A policy at an older or competing checkpoint cannot stand in for
    /// a newer policy during action admission. The signed previous-head chain
    /// commits the prefix, so this check does not rescan all control records.
    pub fn extends(&self, earlier: &Self) -> bool {
        if self.anchor != earlier.anchor || self.records.len() < earlier.records.len() {
            return false;
        }
        let ancestor = if self.records.len() == earlier.records.len() {
            self.head
        } else {
            self.records[earlier.records.len()].record.previous
        };
        ancestor == earlier.head
    }

    pub fn binding(&self, credential: CredentialId) -> Option<&CredentialBinding> {
        self.bindings.get(&credential)
    }

    pub fn authorize(
        &self,
        credential: CredentialId,
        actor: Subject,
        permission: Permission,
    ) -> Result<Authorization, PolicyError> {
        let binding = self
            .bindings
            .get(&credential)
            .ok_or(PolicyError::UnknownCredential)?;
        if binding.revoked_at.is_some() {
            return Err(PolicyError::Revoked);
        }
        if binding.subject != actor {
            return Err(PolicyError::Subject);
        }
        if !binding.permissions.contains(&permission) {
            return Err(PolicyError::Denied);
        }
        Ok(Authorization {
            public_key: binding.public_key,
            subject: actor,
            known_policy: self.head,
        })
    }

    pub fn prepare_control(&self, change: ControlChange, issuer: CredentialId) -> ControlRecord {
        ControlRecord {
            project: self.project(),
            domain: self.domain(),
            sequence: self.records.len() as u64 + 1,
            previous: self.head,
            issuer,
            change,
        }
    }

    pub fn create_control(
        &self,
        change: ControlChange,
        signer: &mut impl Signer,
        confirmation: ContentId,
    ) -> Result<SignedControlRecord, PolicyError> {
        let record = self.prepare_control(change, signer.public_key().credential_id());
        SignedControlRecord::sign_record(record, signer, confirmation)
    }

    /// Validate an unsigned exact next control before accessing a signing
    /// provider. This is a local preflight; apply verifies its actual signature
    /// and rechecks the authoritative state before any mutation.
    pub fn validate_prepared_control(&self, record: &ControlRecord) -> Result<(), PolicyError> {
        if self.records.len() >= MAX_CONTROL_RECORDS {
            return Err(PolicyError::Limit);
        }
        if record.project != self.project() || record.domain != self.domain() {
            return Err(PolicyError::Context);
        }
        if record.sequence != self.records.len() as u64 + 1 || record.previous != self.head {
            return Err(PolicyError::Chain);
        }
        record.canonical_bytes()?;
        self.control_issuer_key(record.issuer)?;
        self.validate_control_change(record)
    }
    fn validate_control_change(&self, record: &ControlRecord) -> Result<(), PolicyError> {
        match &record.change {
            ControlChange::RequireCredentialProofs => {
                if self.credential_proofs_required {
                    return Err(PolicyError::ProofModeActive);
                }
            }
            ControlChange::CredentialLifecycle { ceremony } => {
                if ceremony.challenge.body.issuer != record.issuer {
                    return Err(PolicyError::Issuer);
                }
                ceremony.verify_at(self)?;
            }
            ControlChange::Enroll {
                subject,
                public_key,
                permissions,
            } => {
                if self.credential_proofs_required {
                    return Err(PolicyError::ProofsRequired);
                }
                if public_key.credential_id() == self.anchor.root.credential_id()
                    || self.bindings.contains_key(&public_key.credential_id())
                {
                    return Err(PolicyError::KeyReuse);
                }
                check_role(*subject, permissions)?;
            }
            ControlChange::Revoke { credential } => {
                let binding = self
                    .bindings
                    .get(credential)
                    .ok_or(PolicyError::UnknownCredential)?;
                if binding.revoked_at.is_some() {
                    return Err(PolicyError::Revoked);
                }
            }
            ControlChange::SetPermissions {
                credential,
                permissions,
            } => {
                let binding = self
                    .bindings
                    .get(credential)
                    .ok_or(PolicyError::UnknownCredential)?;
                if binding.revoked_at.is_some() {
                    return Err(PolicyError::Revoked);
                }
                check_role(binding.subject, permissions)?;
            }
        }
        Ok(())
    }

    /// Verify everything before changing any binding or advancing the head.
    pub fn apply(&mut self, signed: SignedControlRecord) -> Result<ContentId, PolicyError> {
        if self.records.len() >= MAX_CONTROL_RECORDS {
            return Err(PolicyError::Limit);
        }
        let record = &signed.record;
        if record.project != self.project() || record.domain != self.domain() {
            return Err(PolicyError::Context);
        }
        if record.sequence != self.records.len() as u64 + 1 || record.previous != self.head {
            return Err(PolicyError::Chain);
        }
        let issuer = self.control_issuer_key(record.issuer)?;
        issuer.verify(&signed.signing_bytes()?, &signed.signature)?;
        self.validate_control_change(record)?;
        let head = signed.id()?;
        match &record.change {
            ControlChange::RequireCredentialProofs => {
                self.credential_proofs_required = true;
            }
            ControlChange::CredentialLifecycle { ceremony } => {
                let body = &ceremony.challenge.body;
                if let Some(previous) = body.purpose.replaced_credential() {
                    let binding = self
                        .bindings
                        .get_mut(&previous)
                        .expect("validated replacement");
                    if binding.revoked_at.is_none() {
                        binding.revoked_at = Some(head);
                    }
                    if let Some(device) = binding.device
                        && self.active_devices.get(&(binding.subject, device)) == Some(&previous)
                    {
                        self.active_devices.remove(&(binding.subject, device));
                    }
                }
                let credential = body.public_key.credential_id();
                self.bindings.insert(
                    credential,
                    CredentialBinding {
                        subject: body.subject,
                        device: Some(body.device),
                        public_key: body.public_key,
                        permissions: body.permissions.clone(),
                        enrolled_at: head,
                        revoked_at: None,
                    },
                );
                self.subjects.insert(body.subject);
                self.devices.insert((body.subject, body.device));
                self.active_devices
                    .insert((body.subject, body.device), credential);
                self.enrollments.insert(body.id);
            }
            ControlChange::Enroll {
                subject,
                public_key,
                permissions,
            } => {
                self.bindings.insert(
                    public_key.credential_id(),
                    CredentialBinding {
                        subject: *subject,
                        device: None,
                        public_key: *public_key,
                        permissions: permissions.clone(),
                        enrolled_at: head,
                        revoked_at: None,
                    },
                );
                self.subjects.insert(*subject);
            }
            ControlChange::Revoke { credential } => {
                let binding = self.bindings.get(credential).expect("validated credential");
                if let Some(device) = binding.device {
                    self.active_devices.remove(&(binding.subject, device));
                }
                self.bindings
                    .get_mut(credential)
                    .expect("validated credential")
                    .revoked_at = Some(head);
            }
            ControlChange::SetPermissions {
                credential,
                permissions,
            } => {
                self.bindings
                    .get_mut(credential)
                    .expect("validated credential")
                    .permissions
                    .clone_from(permissions);
            }
        }
        self.head = head;
        self.records.push(signed);
        Ok(head)
    }
}

pub(crate) fn check_role(subject: Subject, permissions: &[Permission]) -> Result<(), PolicyError> {
    let allowed = permissions.iter().all(|permission| match subject {
        Subject::User(_) => true,
        Subject::Node(_) => matches!(permission, Permission::Compute | Permission::Connect),
        Subject::Service(_) => !matches!(
            permission,
            Permission::Approve | Permission::Deliver | Permission::Administer
        ),
    });
    if !allowed {
        return Err(PolicyError::Role);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::crypto::MemorySigner;

    impl PolicyState {
        fn test_confirm_control(
            &self,
            change: ControlChange,
            signer: &mut impl Signer,
        ) -> Result<SignedControlRecord, PolicyError> {
            let record = self.prepare_control(change, signer.public_key().credential_id());
            let confirmation = record.digest()?;
            SignedControlRecord::sign_record(record, signer, confirmation)
        }
    }

    fn fixture() -> (PolicyState, MemorySigner, MemorySigner, Subject) {
        let root = MemorySigner::from_seed([1; 32]);
        let user = MemorySigner::from_seed([2; 32]);
        let actor = Subject::User(UserId::from_bytes([7; 16]));
        let state = PolicyState::new(TrustAnchor::new(
            ProjectId::from_bytes([3; 16]),
            DomainId::from_bytes([4; 16]),
            root.public_key(),
        ));
        (state, root, user, actor)
    }

    fn enroll(
        state: &mut PolicyState,
        root: &mut MemorySigner,
        subject: Subject,
        signer: &MemorySigner,
        permissions: Vec<Permission>,
    ) -> SignedControlRecord {
        let record = state
            .test_confirm_control(
                ControlChange::Enroll {
                    subject,
                    public_key: signer.public_key(),
                    permissions,
                },
                root,
            )
            .unwrap();
        state.apply(record.clone()).unwrap();
        record
    }

    fn assert_unchanged(state: &PolicyState, before: &PolicyState) {
        assert_eq!(state.head, before.head);
        assert_eq!(state.records, before.records);
        assert_eq!(state.bindings, before.bindings);
    }

    #[test]
    fn enrollment_authorizes_only_explicit_subject_permissions() {
        let (mut state, mut root, user, actor) = fixture();
        assert!(matches!(
            state.authorize(user.public_key().credential_id(), actor, Permission::Edit),
            Err(PolicyError::UnknownCredential)
        ));
        let record = enroll(&mut state, &mut root, actor, &user, vec![Permission::Edit]);
        let auth = state
            .authorize(user.public_key().credential_id(), actor, Permission::Edit)
            .unwrap();
        assert_eq!(auth.public_key, user.public_key());
        assert_eq!(auth.subject, actor);
        assert_eq!(auth.known_policy, record.id().unwrap());
        assert!(matches!(
            state.authorize(
                user.public_key().credential_id(),
                actor,
                Permission::Approve
            ),
            Err(PolicyError::Denied)
        ));
        assert!(matches!(
            state.authorize(
                user.public_key().credential_id(),
                Subject::User(UserId::from_bytes([8; 16])),
                Permission::Edit
            ),
            Err(PolicyError::Subject)
        ));
    }

    #[test]
    fn cross_project_domain_and_anchor_replay_are_rejected() {
        let (mut original, mut root, user, actor) = fixture();
        let record = enroll(
            &mut original,
            &mut root,
            actor,
            &user,
            vec![Permission::Edit],
        );
        for anchor in [
            TrustAnchor::new(
                ProjectId::from_bytes([9; 16]),
                original.domain(),
                root.public_key(),
            ),
            TrustAnchor::new(
                original.project(),
                DomainId::from_bytes([9; 16]),
                root.public_key(),
            ),
            TrustAnchor::new(
                original.project(),
                original.domain(),
                MemorySigner::from_seed([8; 32]).public_key(),
            ),
        ] {
            let mut other = PolicyState::new(anchor);
            let before = other.clone();
            assert!(other.apply(record.clone()).is_err());
            assert_unchanged(&other, &before);
        }
    }

    #[test]
    fn forged_grants_and_unauthorized_issuers_fail_atomically() {
        let (mut state, mut root, mut user, actor) = fixture();
        enroll(&mut state, &mut root, actor, &user, vec![Permission::Edit]);
        let before = state.clone();
        let grant = ControlChange::SetPermissions {
            credential: user.public_key().credential_id(),
            permissions: vec![Permission::Edit, Permission::Administer],
        };
        let unauthorized = state
            .test_confirm_control(grant.clone(), &mut user)
            .unwrap();
        assert!(matches!(
            state.apply(unauthorized),
            Err(PolicyError::Issuer)
        ));
        let mut forged = state.test_confirm_control(grant, &mut root).unwrap();
        forged.record.change = ControlChange::Revoke {
            credential: user.public_key().credential_id(),
        };
        assert!(matches!(
            state.apply(forged),
            Err(PolicyError::Confirmation)
        ));
        assert_unchanged(&state, &before);
    }

    #[test]
    fn delegated_admin_can_control_but_revoked_admin_cannot() {
        let (mut state, mut root, mut admin, actor) = fixture();
        enroll(
            &mut state,
            &mut root,
            actor,
            &admin,
            vec![Permission::Administer],
        );
        let node = MemorySigner::from_seed([9; 32]);
        enroll(
            &mut state,
            &mut admin,
            Subject::Node(NodeId::from_bytes([5; 16])),
            &node,
            vec![Permission::Compute, Permission::Connect],
        );
        let revoke = state
            .test_confirm_control(
                ControlChange::Revoke {
                    credential: admin.public_key().credential_id(),
                },
                &mut root,
            )
            .unwrap();
        state.apply(revoke).unwrap();
        let before = state.clone();
        let denied = state
            .test_confirm_control(
                ControlChange::Revoke {
                    credential: node.public_key().credential_id(),
                },
                &mut admin,
            )
            .unwrap();
        assert!(matches!(state.apply(denied), Err(PolicyError::Issuer)));
        assert_unchanged(&state, &before);
    }

    #[test]
    fn revoked_key_cannot_reenroll_reassign_or_regain_permissions() {
        let (mut state, mut root, user, actor) = fixture();
        enroll(&mut state, &mut root, actor, &user, vec![Permission::Edit]);
        let credential = user.public_key().credential_id();
        let revoke = state
            .test_confirm_control(ControlChange::Revoke { credential }, &mut root)
            .unwrap();
        let revoked_head = state.apply(revoke).unwrap();
        let before = state.clone();
        for subject in [
            actor,
            Subject::Node(NodeId::from_bytes([7; 16])),
            Subject::Service(ServiceId::from_bytes([7; 16])),
        ] {
            let record = state
                .test_confirm_control(
                    ControlChange::Enroll {
                        subject,
                        public_key: user.public_key(),
                        permissions: vec![Permission::Compute],
                    },
                    &mut root,
                )
                .unwrap();
            assert!(matches!(state.apply(record), Err(PolicyError::KeyReuse)));
        }
        let restore = state
            .test_confirm_control(
                ControlChange::SetPermissions {
                    credential,
                    permissions: vec![Permission::Edit],
                },
                &mut root,
            )
            .unwrap();
        assert!(matches!(state.apply(restore), Err(PolicyError::Revoked)));
        assert!(matches!(
            state.authorize(credential, actor, Permission::Edit),
            Err(PolicyError::Revoked)
        ));
        assert_eq!(
            state.binding(credential).unwrap().revoked_at,
            Some(revoked_head)
        );
        assert_unchanged(&state, &before);
    }

    #[test]
    fn root_key_never_becomes_an_action_credential() {
        let (mut state, mut root, _, actor) = fixture();
        let root_key = root.public_key();
        let record = state
            .test_confirm_control(
                ControlChange::Enroll {
                    subject: actor,
                    public_key: root_key,
                    permissions: vec![Permission::Edit],
                },
                &mut root,
            )
            .unwrap();
        assert!(matches!(state.apply(record), Err(PolicyError::KeyReuse)));
        assert!(
            state
                .authorize(root_key.credential_id(), actor, Permission::Edit)
                .is_err()
        );
    }

    #[test]
    fn role_profiles_prevent_machine_human_authority_confusion() {
        let (mut state, mut root, user, _) = fixture();
        for subject in [
            Subject::Node(NodeId::from_bytes([7; 16])),
            Subject::Service(ServiceId::from_bytes([7; 16])),
        ] {
            for permission in Permission::ALL {
                let allowed = match subject {
                    Subject::Node(_) => {
                        matches!(permission, Permission::Compute | Permission::Connect)
                    }
                    _ => !matches!(
                        permission,
                        Permission::Approve | Permission::Deliver | Permission::Administer
                    ),
                };
                let mut candidate = state.clone();
                let record = candidate
                    .test_confirm_control(
                        ControlChange::Enroll {
                            subject,
                            public_key: user.public_key(),
                            permissions: vec![permission],
                        },
                        &mut root,
                    )
                    .unwrap();
                assert_eq!(candidate.apply(record).is_ok(), allowed);
            }
        }
        let service = Subject::Service(ServiceId::from_bytes([8; 16]));
        enroll(
            &mut state,
            &mut root,
            service,
            &user,
            vec![Permission::Compute],
        );
        let before = state.clone();
        let update = state
            .test_confirm_control(
                ControlChange::SetPermissions {
                    credential: user.public_key().credential_id(),
                    permissions: vec![Permission::Administer],
                },
                &mut root,
            )
            .unwrap();
        assert!(matches!(state.apply(update), Err(PolicyError::Role)));
        assert_unchanged(&state, &before);
    }

    #[test]
    fn multiple_user_keys_and_rotation_preserve_historical_attribution() {
        let (mut state, mut root, user, actor) = fixture();
        let original = enroll(&mut state, &mut root, actor, &user, vec![Permission::Edit]);
        let historical = state.clone();
        let replacement = MemorySigner::from_seed([22; 32]);
        enroll(
            &mut state,
            &mut root,
            actor,
            &replacement,
            vec![Permission::Edit],
        );
        assert!(
            state
                .authorize(user.public_key().credential_id(), actor, Permission::Edit)
                .is_ok()
        );
        assert!(
            state
                .authorize(
                    replacement.public_key().credential_id(),
                    actor,
                    Permission::Edit
                )
                .is_ok()
        );
        let revoke = state
            .test_confirm_control(
                ControlChange::Revoke {
                    credential: user.public_key().credential_id(),
                },
                &mut root,
            )
            .unwrap();
        state.apply(revoke).unwrap();
        assert!(
            state
                .authorize(user.public_key().credential_id(), actor, Permission::Edit)
                .is_err()
        );
        assert!(
            historical
                .authorize(user.public_key().credential_id(), actor, Permission::Edit)
                .is_ok()
        );
        assert_eq!(historical.head(), original.id().unwrap());
        assert_eq!(
            state
                .binding(user.public_key().credential_id())
                .unwrap()
                .enrolled_at,
            original.id().unwrap()
        );
        assert_eq!(
            state
                .binding(user.public_key().credential_id())
                .unwrap()
                .subject,
            actor
        );
    }

    #[test]
    fn sequence_head_and_duplicate_records_fail_without_partial_update() {
        let (mut state, mut root, user, actor) = fixture();
        let record = state
            .test_confirm_control(
                ControlChange::Enroll {
                    subject: actor,
                    public_key: user.public_key(),
                    permissions: vec![Permission::Edit],
                },
                &mut root,
            )
            .unwrap();
        for variant in 0..2 {
            let mut wrong = record.clone();
            if variant == 0 {
                wrong.record.sequence = 2;
            } else {
                wrong.record.previous = ContentId::from_bytes([0; 32]);
            }
            let before = state.clone();
            assert!(matches!(state.apply(wrong), Err(PolicyError::Chain)));
            assert_unchanged(&state, &before);
        }
        state.apply(record.clone()).unwrap();
        let before = state.clone();
        assert!(matches!(state.apply(record), Err(PolicyError::Chain)));
        assert_unchanged(&state, &before);
    }

    #[test]
    fn updates_remove_permissions_without_erasing_original_bindings() {
        let (mut state, mut root, user, actor) = fixture();
        enroll(
            &mut state,
            &mut root,
            actor,
            &user,
            vec![Permission::Edit, Permission::Comment],
        );
        let prior = state.clone();
        let update = state
            .test_confirm_control(
                ControlChange::SetPermissions {
                    credential: user.public_key().credential_id(),
                    permissions: vec![],
                },
                &mut root,
            )
            .unwrap();
        state.apply(update).unwrap();
        assert!(
            state
                .authorize(user.public_key().credential_id(), actor, Permission::Edit)
                .is_err()
        );
        assert!(
            prior
                .authorize(user.public_key().credential_id(), actor, Permission::Edit)
                .is_ok()
        );
        assert_eq!(
            state
                .binding(user.public_key().credential_id())
                .unwrap()
                .subject,
            actor
        );
    }

    #[test]
    fn strict_transport_rejects_unknown_fields_and_unbounded_permissions() {
        let (state, mut root, user, actor) = fixture();
        let signed = state
            .test_confirm_control(
                ControlChange::Enroll {
                    subject: actor,
                    public_key: user.public_key(),
                    permissions: vec![Permission::Edit],
                },
                &mut root,
            )
            .unwrap();
        let value = serde_json::to_value(&signed).unwrap();
        let restored: SignedControlRecord = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(signed, restored);
        for location in ["", "record", "change", "subject"] {
            let mut altered = value.clone();
            let object = match location {
                "record" => altered["record"].as_object_mut().unwrap(),
                "change" => altered["record"]["change"].as_object_mut().unwrap(),
                "subject" => altered["record"]["change"]["subject"]
                    .as_object_mut()
                    .unwrap(),
                _ => altered.as_object_mut().unwrap(),
            };
            object.insert("unknown".into(), serde_json::json!(true));
            assert!(
                serde_json::from_value::<SignedControlRecord>(altered).is_err(),
                "{location}"
            );
        }
        for permissions in [
            serde_json::json!(["edit", "edit"]),
            serde_json::json!(["comment", "edit"]),
            serde_json::json!(["superuser"]),
            serde_json::json!(vec!["edit"; 1_000]),
        ] {
            let mut altered = value.clone();
            altered["record"]["change"]["permissions"] = permissions;
            assert!(serde_json::from_value::<SignedControlRecord>(altered).is_err());
        }
    }

    #[test]
    fn canonical_signatures_survive_json_field_order_but_not_changed_semantics() {
        let (state, mut root, user, actor) = fixture();
        let signed = state
            .test_confirm_control(
                ControlChange::Enroll {
                    subject: actor,
                    public_key: user.public_key(),
                    permissions: vec![Permission::Edit, Permission::Comment],
                },
                &mut root,
            )
            .unwrap();
        let bytes = signed.record.canonical_bytes().unwrap();
        assert!(bytes.starts_with(b"bimv.policy.control.v1\0"));
        assert!(bytes.len() <= MAX_CONTROL_BYTES);
        root.public_key()
            .verify(&signed.signing_bytes().unwrap(), &signed.signature)
            .unwrap();
        let json = serde_json::to_string_pretty(&signed).unwrap();
        let restored: SignedControlRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.id().unwrap(), signed.id().unwrap());
        let mut altered = restored;
        altered.record.change = ControlChange::Enroll {
            subject: actor,
            public_key: user.public_key(),
            permissions: vec![Permission::Edit],
        };
        altered.confirmation = altered.record.digest().unwrap();
        assert!(
            root.public_key()
                .verify(&altered.signing_bytes().unwrap(), &altered.signature)
                .is_err()
        );
    }

    #[test]
    fn replay_reconstructs_only_verified_records_and_stops_at_tampering() {
        let (mut state, mut root, user, actor) = fixture();
        enroll(&mut state, &mut root, actor, &user, vec![Permission::Edit]);
        let update = state
            .test_confirm_control(
                ControlChange::SetPermissions {
                    credential: user.public_key().credential_id(),
                    permissions: vec![Permission::Comment],
                },
                &mut root,
            )
            .unwrap();
        state.apply(update).unwrap();
        let mut restored = PolicyState::new(state.anchor.clone());
        for record in state.records() {
            restored.apply(record.clone()).unwrap();
        }
        assert_unchanged(&restored, &state);
        let mut tampered = state.records[1].clone();
        tampered.record.issuer = user.public_key().credential_id();
        let mut partial = PolicyState::new(state.anchor.clone());
        partial.apply(state.records[0].clone()).unwrap();
        let before = partial.clone();
        assert!(partial.apply(tampered).is_err());
        assert_unchanged(&partial, &before);
    }

    #[test]
    fn canonical_control_and_confirmed_envelope_known_answers() {
        let mut key = [0; 32];
        hex::decode_to_slice(
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            &mut key,
        )
        .unwrap();
        let record = ControlRecord {
            project: ProjectId::from_bytes([3; 16]),
            domain: DomainId::from_bytes([4; 16]),
            sequence: u64::MAX,
            previous: ContentId::from_bytes([5; 32]),
            issuer: CredentialId::from_bytes([6; 32]),
            change: ControlChange::Enroll {
                subject: Subject::User(UserId::from_bytes([7; 16])),
                public_key: PublicKey::from_bytes(key).unwrap(),
                permissions: vec![Permission::Edit, Permission::Comment],
            },
        };
        // Independently assembled fixed-width control and confirmation vectors.
        let body = record.canonical_bytes().unwrap();
        assert_eq!(body.len(), 180);
        assert_eq!(
            record.digest().unwrap().to_string(),
            "6df9cdcf6a2777a61a9fb20603e5b276e787920fa9ae70d3edfd11c91b352069"
        );
        let envelope = confirmed_control_bytes(&record, record.digest().unwrap()).unwrap();
        assert_eq!(envelope.len(), 247);
        assert_eq!(
            ContentId::hash(&envelope).to_string(),
            "c2a60e1ff45441653e220ff811f4d8de467083c11bc78f124180eddc8a09b436"
        );
    }

    #[test]
    fn controls_require_exact_confirmation_before_provider_signing() {
        struct CountingProvider {
            inner: MemorySigner,
            calls: usize,
        }
        impl Signer for CountingProvider {
            fn public_key(&self) -> PublicKey {
                self.inner.public_key()
            }
            fn sign(&mut self, bytes: &[u8]) -> Result<Signature, CryptoError> {
                self.calls += 1;
                self.inner.sign(bytes)
            }
        }
        let (mut state, root, user, actor) = fixture();
        let mut provider = CountingProvider {
            inner: root,
            calls: 0,
        };
        let change = ControlChange::Enroll {
            subject: actor,
            public_key: user.public_key(),
            permissions: vec![Permission::Edit],
        };
        let record = state.prepare_control(change.clone(), provider.public_key().credential_id());
        let confirmation = record.digest().unwrap();
        assert!(matches!(
            state.create_control(
                change.clone(),
                &mut provider,
                ContentId::from_bytes([0; 32])
            ),
            Err(PolicyError::Confirmation)
        ));
        assert_eq!(provider.calls, 0);
        let mut wrong_issuer = record.clone();
        wrong_issuer.issuer = user.public_key().credential_id();
        let wrong_issuer_confirmation = wrong_issuer.digest().unwrap();
        assert!(matches!(
            SignedControlRecord::sign_record(
                wrong_issuer,
                &mut provider,
                wrong_issuer_confirmation
            ),
            Err(PolicyError::Signer)
        ));
        assert_eq!(provider.calls, 0);
        let signed = state
            .create_control(change, &mut provider, confirmation)
            .unwrap();
        assert_eq!(provider.calls, 1);
        let before = state.clone();
        let mut altered = signed.clone();
        altered.confirmation = ContentId::from_bytes([0; 32]);
        assert!(matches!(
            state.apply(altered),
            Err(PolicyError::Confirmation)
        ));
        assert_unchanged(&state, &before);
        let mut altered = signed.clone();
        if let ControlChange::Enroll { permissions, .. } = &mut altered.record.change {
            permissions.push(Permission::Administer);
        }
        altered.confirmation = altered.record.digest().unwrap();
        assert!(matches!(state.apply(altered), Err(PolicyError::Crypto(_))));
        assert_unchanged(&state, &before);
        let mut missing = serde_json::to_value(&signed).unwrap();
        missing.as_object_mut().unwrap().remove("confirmation");
        assert!(serde_json::from_value::<SignedControlRecord>(missing).is_err());
        state.apply(signed).unwrap();
        assert!(
            state
                .authorize(user.public_key().credential_id(), actor, Permission::Edit)
                .is_ok()
        );
    }

    #[test]
    fn signing_rejects_faulty_provider_output() {
        struct WrongProvider {
            claimed: MemorySigner,
            actual: MemorySigner,
        }
        impl Signer for WrongProvider {
            fn public_key(&self) -> PublicKey {
                self.claimed.public_key()
            }
            fn sign(&mut self, bytes: &[u8]) -> Result<Signature, CryptoError> {
                self.actual.sign(bytes)
            }
        }
        let (state, _, user, actor) = fixture();
        let mut wrong = WrongProvider {
            claimed: MemorySigner::from_seed([1; 32]),
            actual: MemorySigner::from_seed([99; 32]),
        };
        assert!(matches!(
            state.test_confirm_control(
                ControlChange::Enroll {
                    subject: actor,
                    public_key: user.public_key(),
                    permissions: vec![Permission::Edit],
                },
                &mut wrong
            ),
            Err(PolicyError::Crypto(_))
        ));
    }

    #[test]
    fn lineage_accepts_only_actual_ancestors_and_rejects_rollback_or_forks() {
        let (mut current, mut root, user, actor) = fixture();
        let genesis = current.clone();
        assert!(genesis.extends(&genesis));
        enroll(
            &mut current,
            &mut root,
            actor,
            &user,
            vec![Permission::Edit],
        );
        let earlier = current.clone();
        let update = current
            .test_confirm_control(
                ControlChange::SetPermissions {
                    credential: user.public_key().credential_id(),
                    permissions: vec![Permission::Comment],
                },
                &mut root,
            )
            .unwrap();
        current.apply(update).unwrap();
        assert!(current.extends(&genesis));
        assert!(current.extends(&earlier));
        assert!(current.extends(&current));
        assert!(!earlier.extends(&current));
        assert!(!genesis.extends(&earlier));
        let mut competing = earlier.clone();
        let conflicting = competing
            .test_confirm_control(
                ControlChange::Revoke {
                    credential: user.public_key().credential_id(),
                },
                &mut root,
            )
            .unwrap();
        competing.apply(conflicting).unwrap();
        assert!(competing.extends(&earlier));
        assert!(!competing.extends(&current));
        assert!(!current.extends(&competing));
        let mut separate = genesis;
        let another = MemorySigner::from_seed([90; 32]);
        enroll(
            &mut separate,
            &mut root,
            actor,
            &another,
            vec![Permission::Edit],
        );
        assert!(!current.extends(&separate));
        for anchor in [
            TrustAnchor::new(current.project(), current.domain(), another.public_key()),
            TrustAnchor::new(
                ProjectId::from_bytes([80; 16]),
                current.domain(),
                root.public_key(),
            ),
            TrustAnchor::new(
                current.project(),
                DomainId::from_bytes([80; 16]),
                root.public_key(),
            ),
        ] {
            assert!(!current.extends(&PolicyState::new(anchor)));
        }
    }

    #[test]
    fn record_budget_refuses_further_control_without_losing_history() {
        let (mut state, mut root, user, actor) = fixture();
        let signed = enroll(&mut state, &mut root, actor, &user, vec![Permission::Edit]);
        // Exercise the exhaustion guard without performing tens of thousands of signatures.
        state.records.resize(MAX_CONTROL_RECORDS, signed);
        let update = state
            .test_confirm_control(
                ControlChange::SetPermissions {
                    credential: user.public_key().credential_id(),
                    permissions: vec![],
                },
                &mut root,
            )
            .unwrap();
        let prior_head = state.head();
        assert!(matches!(state.apply(update), Err(PolicyError::Limit)));
        assert_eq!(state.records.len(), MAX_CONTROL_RECORDS);
        assert_eq!(state.head(), prior_head);
        assert!(
            state
                .authorize(user.public_key().credential_id(), actor, Permission::Edit)
                .is_ok()
        );
    }
    #[test]
    fn signed_proof_mode_is_one_way_and_rejects_later_legacy_enrollment() {
        let (mut state, mut root, user, actor) = fixture();
        enroll(&mut state, &mut root, actor, &user, vec![Permission::Edit]);
        let prior = state.clone();
        assert!(!state.credential_proofs_required());
        let marker = state
            .test_confirm_control(ControlChange::RequireCredentialProofs, &mut root)
            .unwrap();
        assert!(
            marker
                .record
                .canonical_bytes()
                .unwrap()
                .starts_with(b"bimv.policy.control.v2\0")
        );
        let marker_id = state.apply(marker.clone()).unwrap();
        assert!(state.credential_proofs_required());
        let other = MemorySigner::from_seed([9; 32]);
        let legacy = state
            .test_confirm_control(
                ControlChange::Enroll {
                    subject: Subject::User(UserId::from_bytes([9; 16])),
                    public_key: other.public_key(),
                    permissions: vec![Permission::Edit],
                },
                &mut root,
            )
            .unwrap();
        assert!(matches!(
            state.apply(legacy),
            Err(PolicyError::ProofsRequired)
        ));
        assert_eq!(state.head(), marker_id);
        assert!(state.binding(other.public_key().credential_id()).is_none());
        let repeated = state
            .test_confirm_control(ControlChange::RequireCredentialProofs, &mut root)
            .unwrap();
        assert!(matches!(
            state.apply(repeated),
            Err(PolicyError::ProofModeActive)
        ));
        assert_eq!(state.head(), marker_id);
        let mut replay = prior.clone();
        replay.apply(marker).unwrap();
        assert!(replay.credential_proofs_required());
        assert_eq!(replay.head(), state.head());
        assert_eq!(
            prior
                .binding(user.public_key().credential_id())
                .unwrap()
                .device,
            None
        );
    }
    #[test]
    fn proof_activation_needs_valid_authority_signature_and_exact_confirmation() {
        let (state, mut root, user, _) = fixture();
        let marker = state
            .test_confirm_control(ControlChange::RequireCredentialProofs, &mut root)
            .unwrap();
        for bad in [0, 1, 2] {
            let mut signed = marker.clone();
            match bad {
                0 => signed.signature = Signature::from_bytes([0; 64]),
                1 => signed.confirmation = ContentId::hash(b"other confirmation"),
                _ => signed.record.issuer = user.public_key().credential_id(),
            }
            let mut trial = state.clone();
            assert!(trial.apply(signed).is_err());
            assert!(!trial.credential_proofs_required());
            assert_eq!(trial.head(), state.head());
        }
    }
    #[test]
    fn proof_activation_uses_distinct_version_two_conformance_bytes() {
        let record = ControlRecord {
            project: ProjectId::from_bytes([3; 16]),
            domain: DomainId::from_bytes([4; 16]),
            sequence: u64::MAX,
            previous: ContentId::from_bytes([5; 32]),
            issuer: CredentialId::from_bytes([6; 32]),
            change: ControlChange::RequireCredentialProofs,
        };
        assert_eq!(record.canonical_bytes().unwrap().len(), 128);
        assert_eq!(
            record.digest().unwrap().to_string(),
            "54f7dd426fed9014e2c839d5fa19304f04f3202ead0d37c3ba92925fa885308b"
        );
        let bytes = confirmed_control_bytes(&record, record.digest().unwrap()).unwrap();
        assert_eq!(bytes.len(), 195);
        assert_eq!(
            ContentId::hash(&bytes).to_string(),
            "4521dbee46c51c4906e012d102d3731433c444470f4d09d1cb2413a0ac45b50d"
        );
    }
    #[test]
    fn prepared_control_preflight_checks_exact_context_and_semantics_without_mutating() {
        let (mut state, mut root, user, actor) = fixture();
        let marker = state.prepare_control(
            ControlChange::RequireCredentialProofs,
            root.public_key().credential_id(),
        );
        state.validate_prepared_control(&marker).unwrap();
        assert!(!state.credential_proofs_required());
        for mode in 0..4 {
            let mut invalid = marker.clone();
            match mode {
                0 => invalid.project = ProjectId::from_bytes([9; 16]),
                1 => invalid.sequence += 1,
                2 => invalid.previous = ContentId::hash(b"other head"),
                _ => invalid.issuer = user.public_key().credential_id(),
            }
            assert!(state.validate_prepared_control(&invalid).is_err());
            assert!(!state.credential_proofs_required());
        }
        let digest = marker.digest().unwrap();
        state
            .apply(SignedControlRecord::sign_record(marker, &mut root, digest).unwrap())
            .unwrap();
        let legacy = state.prepare_control(
            ControlChange::Enroll {
                subject: actor,
                public_key: user.public_key(),
                permissions: vec![Permission::Edit],
            },
            root.public_key().credential_id(),
        );
        assert!(matches!(
            state.validate_prepared_control(&legacy),
            Err(PolicyError::ProofsRequired)
        ));
        assert!(state.bindings().next().is_none());
    }
}
