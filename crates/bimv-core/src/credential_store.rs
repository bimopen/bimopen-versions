// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Permanent project-wide public credential reservations.
//!
//! Reservations are derived from retained authority evidence. They do not
//! authenticate an imported root or provide a protected host trust store.
use crate::native_write::NativeWrite;
#[cfg(test)]
use crate::repository::FORMAT_V4;
use crate::{
    ContentId, CredentialId, DomainId, EnrollmentId, Error, NodeId, PreparedPolicyWrite,
    Repository, Result,
    authority_store::{ANCHORS, CONTROLS, decode_control},
    identity::{
        crypto::PublicKey,
        policy::{ControlChange, PolicyState, Subject, TrustAnchor},
    },
    repository::META,
    schema::{self, Profile},
};
use redb::{Durability, ReadTransaction, ReadableTable, ReadableTableMetadata, TableDefinition};
use serde::{Deserialize, Serialize};

pub(crate) const PROJECT_CREDENTIALS: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("project_credentials");
pub(crate) const ENROLLMENT_CHALLENGES: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("enrollment_challenges");
pub(crate) const MAX_PROJECT_CREDENTIAL_JSON_BYTES: usize = 512;
const MAX_PROJECT_CREDENTIALS: u64 =
    1024 * (crate::identity::policy::MAX_CONTROL_RECORDS as u64 + 1);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProjectCredentialBinding {
    AuthorityRoot,
    Subject {
        subject: Subject,
        device: Option<NodeId>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCredential {
    pub public_key: PublicKey,
    pub binding: ProjectCredentialBinding,
}

impl ProjectCredential {
    pub fn credential(&self) -> CredentialId {
        self.public_key.credential_id()
    }
    pub(crate) fn canonical_bytes(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self).map_err(|e| Error::Invalid(e.to_string()))?;
        if bytes.len() > MAX_PROJECT_CREDENTIAL_JSON_BYTES {
            return Err(Error::Limit("project credential reservation bytes"));
        }
        Ok(bytes)
    }
}

pub(crate) fn decode_project_credential(bytes: &[u8]) -> Result<ProjectCredential> {
    if bytes.len() > MAX_PROJECT_CREDENTIAL_JSON_BYTES {
        return Err(Error::Limit("project credential reservation bytes"));
    }
    let credential: ProjectCredential = serde_json::from_slice(bytes)
        .map_err(|e| Error::Integrity(format!("invalid project credential reservation: {e}")))?;
    if credential.canonical_bytes()? != bytes {
        return Err(Error::Integrity(
            "noncanonical project credential reservation".into(),
        ));
    }
    Ok(credential)
}

fn insert_reservation(tx: &NativeWrite, expected: ProjectCredential) -> Result<()> {
    let mut table = tx.open_table(PROJECT_CREDENTIALS)?;
    let key = expected.credential();
    if let Some(value) = table.get(key.as_bytes().as_slice())? {
        let old = decode_project_credential(value.value())?;
        if old.credential() != key {
            return Err(Error::Integrity(
                "project credential index does not match its key".into(),
            ));
        }
        if old != expected {
            return Err(Error::Invalid(
                "credential has a conflicting permanent project subject, device, or authority role"
                    .into(),
            ));
        }
        return Ok(());
    }
    if table.len()? >= MAX_PROJECT_CREDENTIALS {
        return Err(Error::Limit("project credential reservation count"));
    }
    let bytes = expected.canonical_bytes()?;
    table.insert(key.as_bytes().as_slice(), bytes.as_slice())?;
    Ok(())
}

pub(crate) fn reserve_root(tx: &NativeWrite, public_key: PublicKey) -> Result<()> {
    insert_reservation(
        tx,
        ProjectCredential {
            public_key,
            binding: ProjectCredentialBinding::AuthorityRoot,
        },
    )
}

pub(crate) fn reserve_subject(
    tx: &NativeWrite,
    public_key: PublicKey,
    subject: Subject,
    device: Option<NodeId>,
) -> Result<()> {
    insert_reservation(
        tx,
        ProjectCredential {
            public_key,
            binding: ProjectCredentialBinding::Subject { subject, device },
        },
    )
}

pub(crate) fn project_credential_in_transaction(
    tx: &NativeWrite,
    credential: CredentialId,
) -> Result<ProjectCredential> {
    let table = tx.open_table(PROJECT_CREDENTIALS)?;
    let value = table
        .get(credential.as_bytes().as_slice())?
        .ok_or_else(|| {
            Error::Integrity("missing permanent project credential reservation".into())
        })?;
    let result = decode_project_credential(value.value())?;
    if result.credential() != credential {
        return Err(Error::Integrity(
            "project credential index does not match its key".into(),
        ));
    }
    Ok(result)
}

pub(crate) fn require_root_reservation(tx: &NativeWrite, root: PublicKey) -> Result<()> {
    if !schema::write_profile(tx)?.has_credential_lifecycle() {
        return Ok(());
    }
    let expected = ProjectCredential {
        public_key: root,
        binding: ProjectCredentialBinding::AuthorityRoot,
    };
    if project_credential_in_transaction(tx, root.credential_id())? != expected {
        return Err(Error::Integrity(
            "authority root lacks its permanent project reservation".into(),
        ));
    }
    Ok(())
}

pub(crate) fn challenge_key(domain: DomainId, enrollment: EnrollmentId) -> [u8; 32] {
    let mut key = [0; 32];
    key[..16].copy_from_slice(domain.as_bytes());
    key[16..].copy_from_slice(enrollment.as_bytes());
    key
}

fn require_binding_reservation(
    tx: &NativeWrite,
    policy: &PolicyState,
    credential: CredentialId,
) -> Result<()> {
    let binding = policy.binding(credential).ok_or_else(|| {
        Error::Integrity("control credential lacks retained binding evidence".into())
    })?;
    let expected = ProjectCredential {
        public_key: binding.public_key,
        binding: ProjectCredentialBinding::Subject {
            subject: binding.subject,
            device: binding.device,
        },
    };
    if project_credential_in_transaction(tx, credential)? != expected {
        return Err(Error::Integrity(
            "control credential conflicts with its permanent project reservation".into(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_control_index(
    tx: &NativeWrite,
    record: &crate::identity::policy::SignedControlRecord,
    policy: &PolicyState,
    replayed: bool,
) -> Result<()> {
    if !schema::write_profile(tx)?.has_credential_lifecycle() {
        return Ok(());
    }
    if record.record.issuer != policy.root_credential() {
        require_binding_reservation(tx, policy, record.record.issuer)?;
    }
    match &record.record.change {
        ControlChange::Enroll {
            subject,
            public_key,
            ..
        } => {
            if !replayed {
                return Err(Error::Invalid(
                    "new legacy enrollment is disabled in the credential lifecycle profile".into(),
                ));
            }
            let expected = ProjectCredential {
                public_key: *public_key,
                binding: ProjectCredentialBinding::Subject {
                    subject: *subject,
                    device: None,
                },
            };
            if project_credential_in_transaction(tx, public_key.credential_id())? != expected {
                return Err(Error::Integrity(
                    "legacy control conflicts with its permanent project reservation".into(),
                ));
            }
        }
        ControlChange::CredentialLifecycle { ceremony } => {
            let body = &ceremony.challenge.body;
            if let Some(previous) = body.purpose.existing_credential() {
                require_binding_reservation(tx, policy, previous)?;
            }
            if replayed {
                let expected = ProjectCredential {
                    public_key: body.public_key,
                    binding: ProjectCredentialBinding::Subject {
                        subject: body.subject,
                        device: Some(body.device),
                    },
                };
                if project_credential_in_transaction(tx, body.public_key.credential_id())?
                    != expected
                {
                    return Err(Error::Integrity(
                        "lifecycle control conflicts with its permanent project reservation".into(),
                    ));
                }
                let table = tx.open_table(ENROLLMENT_CHALLENGES)?;
                let value = table
                    .get(challenge_key(record.record.domain, body.id).as_slice())?
                    .ok_or_else(|| {
                        Error::Integrity(
                            "lifecycle control lacks its retained challenge receipt".into(),
                        )
                    })?;
                if value.value()
                    != record
                        .id()
                        .map_err(|e| Error::Integrity(e.to_string()))?
                        .as_bytes()
                {
                    return Err(Error::Integrity(
                        "enrollment challenge receipt does not match its original control".into(),
                    ));
                }
            }
        }
        ControlChange::RequireCredentialProofs => {}
        ControlChange::Revoke { credential } | ControlChange::SetPermissions { credential, .. } => {
            require_binding_reservation(tx, policy, *credential)?;
        }
    }
    Ok(())
}

/// Called only after policy validation, in the same writer transaction as the
/// control. An exact old control replay is handled before this function.
pub(crate) fn retain_control_reservations(
    tx: &NativeWrite,
    record: &crate::identity::policy::SignedControlRecord,
) -> Result<()> {
    let lifecycle = schema::write_profile(tx)?.has_credential_lifecycle();
    if !lifecycle && record.record.change.requires_credential_profile() {
        return Err(Error::Invalid(
            "credential lifecycle controls require the explicit lifecycle profile upgrade".into(),
        ));
    }
    match &record.record.change {
        ControlChange::CredentialLifecycle { ceremony } => {
            if !lifecycle {
                return Err(Error::Invalid(
                    "credential lifecycle controls require the explicit lifecycle profile upgrade"
                        .into(),
                ));
            }
            let body = &ceremony.challenge.body;
            let key = challenge_key(record.record.domain, body.id);
            let mut challenges = tx.open_table(ENROLLMENT_CHALLENGES)?;
            if challenges.get(key.as_slice())?.is_some() {
                return Err(Error::Invalid(
                    "enrollment challenge has already been consumed".into(),
                ));
            }
            reserve_subject(tx, body.public_key, body.subject, Some(body.device))?;
            let id = record.id().map_err(|e| Error::Invalid(e.to_string()))?;
            challenges.insert(key.as_slice(), id.as_bytes().as_slice())?;
        }
        ControlChange::Enroll { .. } if lifecycle => {
            return Err(Error::Invalid(
                "new legacy enrollment is disabled in the credential lifecycle profile".into(),
            ));
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn require_action_device(
    tx: &NativeWrite,
    action: &crate::identity::action::SignedAction,
    binding: &crate::identity::policy::CredentialBinding,
) -> Result<()> {
    let expected = ProjectCredential {
        public_key: binding.public_key,
        binding: ProjectCredentialBinding::Subject {
            subject: binding.subject,
            device: binding.device,
        },
    };
    if binding.subject != action.body.actor
        || project_credential_in_transaction(tx, action.body.credential)? != expected
    {
        return Err(Error::Integrity(
            "action does not match its permanent project credential reservation".into(),
        ));
    }
    if binding.device != Some(action.body.node) {
        return Err(Error::Invalid(
            "new realization requires the enrolled credential's exact known device".into(),
        ));
    }
    Ok(())
}

pub(crate) fn presented_credential_decision(
    tx: &NativeWrite,
    action: &crate::identity::action::SignedAction,
    decision: crate::identity::dossier::PresentedPolicyDecision,
) -> Result<crate::identity::dossier::PresentedPolicyDecision> {
    if !schema::write_profile(tx)?.has_credential_lifecycle() {
        return Ok(decision);
    }
    let reservation = project_credential_in_transaction(tx, action.body.credential)?;
    match reservation.binding {
        ProjectCredentialBinding::Subject { subject, device } if subject == action.body.actor => {
            if device == Some(action.body.node) {
                return Ok(decision);
            }
            // Keep valid old evidence retainable without describing an unknown
            // device as an eligible strict-profile realization credential.
            Ok(crate::identity::dossier::PresentedPolicyDecision::Denied {
                reason: "credential lacks the exact enrolled device required for new realization"
                    .into(),
            })
        }
        _ => Err(Error::Integrity(
            "action subject conflicts with the permanent project credential reservation".into(),
        )),
    }
}

fn require_lifecycle_read(tx: &ReadTransaction) -> Result<()> {
    if !schema::read_profile(tx)?.has_credential_lifecycle() {
        return Err(Error::Invalid(
            "credential lifecycle profile is not enabled".into(),
        ));
    }
    Ok(())
}

impl Repository {
    /// Explicit V3-to-V4 upgrade. Every old row and identity is retained. A
    /// historical role or subject conflict aborts without choosing an identity.
    pub fn enable_credential_lifecycle(
        &self,
        activations: &[crate::identity::policy::SignedControlRecord],
    ) -> Result<()> {
        self.check_storage_health()?;
        self.prepare_credential_lifecycle(activations)?.commit()
    }

    /// Validate the complete upgrade and stage every native row before a host
    /// pending barrier. Domains are replayed sequentially; no policy snapshot
    /// collection is retained. Dropping aborts the profile and all derived rows.
    pub fn prepare_credential_lifecycle(
        &self,
        activations: &[crate::identity::policy::SignedControlRecord],
    ) -> Result<PreparedPolicyWrite<'_>> {
        self.check_storage_health()?;
        if activations.len() > 1024 {
            return Err(Error::Limit("credential activation count"));
        }
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        let original_profile = schema::write_profile(&tx)?;
        match original_profile.base() {
            Profile::CredentialLifecycle => {
                let controls = tx.open_table(CONTROLS)?;
                let mut domains = std::collections::BTreeSet::new();
                for activation in activations {
                    if activation.record.project != self.project
                        || !domains.insert(activation.record.domain)
                        || !matches!(
                            activation.record.change,
                            ControlChange::RequireCredentialProofs
                        )
                    {
                        return Err(Error::Invalid(
                            "invalid or duplicate credential activation".into(),
                        ));
                    }
                    let mut key = [0; 24];
                    key[..16].copy_from_slice(activation.record.domain.as_bytes());
                    key[16..].copy_from_slice(&activation.record.sequence.to_be_bytes());
                    let old = controls
                        .get(key.as_slice())?
                        .ok_or_else(|| Error::Invalid("activation is not retained".into()))?;
                    if decode_control(old.value())? != *activation {
                        return Err(Error::Invalid(
                            "activation differs from retained history".into(),
                        ));
                    }
                }
                return Ok(PreparedPolicyWrite::replay(None, &self.db));
            }
            Profile::Realization => {}
            _ => {
                return Err(Error::Invalid(
                    "credential lifecycle upgrade requires signed realization profile 3".into(),
                ));
            }
        }
        tx.open_table(PROJECT_CREDENTIALS)?;
        tx.open_table(ENROLLMENT_CHALLENGES)?;
        let anchors = tx.open_table(ANCHORS)?;
        let mut controls = tx.open_table(CONTROLS)?;
        let mut activation_by_domain = std::collections::BTreeMap::new();
        for activation in activations {
            if activation.record.project != self.project
                || !matches!(
                    activation.record.change,
                    ControlChange::RequireCredentialProofs
                )
                || activation_by_domain
                    .insert(activation.record.domain, activation)
                    .is_some()
            {
                return Err(Error::Invalid(
                    "invalid or duplicate credential activation".into(),
                ));
            }
        }
        if activation_by_domain.len() as u64 != anchors.len()? {
            return Err(Error::Invalid(
                "upgrade requires exactly one signed activation for every authority domain".into(),
            ));
        }
        if anchors.len()? > 1024 {
            return Err(Error::Limit("authority domain count"));
        }
        for row in anchors.iter()? {
            let (domain, root) = row?;
            if domain.value().len() != 16 {
                return Err(Error::Integrity("invalid declared authority domain".into()));
            }
            let key = PublicKey::from_bytes(
                root.value()
                    .try_into()
                    .map_err(|_| Error::Integrity("invalid declared authority key".into()))?,
            )
            .map_err(|e| Error::Integrity(e.to_string()))?;
            reserve_root(&tx, key)?;
        }
        let mut verified_controls = 0u64;
        for row in anchors.iter()? {
            let (domain, root) = row?;
            let domain =
                DomainId::from_bytes(domain.value().try_into().expect("checked authority domain"));
            let root =
                PublicKey::from_bytes(root.value().try_into().expect("checked authority key"))
                    .map_err(|e| Error::Integrity(e.to_string()))?;
            let mut policy = PolicyState::new(TrustAnchor::new(self.project, domain, root));
            let mut lower = [0; 24];
            lower[..16].copy_from_slice(domain.as_bytes());
            let mut upper = lower;
            upper[16..].fill(255);
            for row in controls.range(lower.as_slice()..=upper.as_slice())? {
                let (key, value) = row?;
                let record = decode_control(value.value())?;
                let sequence = policy.records().len() as u64 + 1;
                let mut expected = lower;
                expected[16..].copy_from_slice(&sequence.to_be_bytes());
                if key.value() != expected {
                    return Err(Error::Integrity(
                        "noncontiguous authority control index".into(),
                    ));
                }
                if matches!(
                    record.record.change,
                    ControlChange::CredentialLifecycle { .. }
                        | ControlChange::RequireCredentialProofs
                ) {
                    return Err(Error::Integrity(
                        "lifecycle control exists before profile upgrade".into(),
                    ));
                }
                policy
                    .apply(record.clone())
                    .map_err(|e| Error::Integrity(e.to_string()))?;
                if let ControlChange::Enroll {
                    subject,
                    public_key,
                    ..
                } = record.record.change
                {
                    reserve_subject(&tx, public_key, subject, None)?;
                }
                verified_controls += 1;
            }
            let activation = activation_by_domain.remove(&domain).ok_or_else(|| {
                Error::Invalid("missing signed activation for authority domain".into())
            })?;
            policy
                .apply(activation.clone())
                .map_err(|e| Error::Invalid(format!("invalid credential activation: {e}")))?;
            let mut key = lower;
            key[16..].copy_from_slice(&activation.record.sequence.to_be_bytes());
            let bytes =
                serde_json::to_vec(activation).map_err(|e| Error::Invalid(e.to_string()))?;
            if bytes.len() > crate::authority_store::MAX_CONTROL_JSON_BYTES {
                return Err(Error::Limit("authority control bytes"));
            }
            controls.insert(key.as_slice(), bytes.as_slice())?;
        }
        if !activation_by_domain.is_empty()
            || verified_controls + activations.len() as u64 != controls.len()?
        {
            return Err(Error::Integrity(
                "orphan authority controls prevent credential migration".into(),
            ));
        }
        drop(controls);
        drop(anchors);
        tx.open_table(META)?.insert(
            "format",
            original_profile
                .with_base(Profile::CredentialLifecycle)
                .marker(),
        )?;
        Ok(PreparedPolicyWrite::pending(tx, None, None))
    }

    /// Look up a permanent public reservation without treating absence as an
    /// integrity failure. Older valid profiles have no project-wide registry.
    /// This is a pinned read-only lookup, not enrollment or trust validation.
    pub fn find_project_credential(
        &self,
        credential: CredentialId,
    ) -> Result<Option<ProjectCredential>> {
        self.check_storage_health()?;
        let tx = self.db.begin_read()?;
        if !schema::read_profile(&tx)?.has_credential_lifecycle() {
            return Ok(None);
        }
        let table = tx.open_table(PROJECT_CREDENTIALS)?;
        let Some(value) = table.get(credential.as_bytes().as_slice())? else {
            return Ok(None);
        };
        let result = decode_project_credential(value.value())?;
        if result.credential() != credential {
            return Err(Error::Integrity(
                "project credential index does not match its key".into(),
            ));
        }
        Ok(Some(result))
    }

    pub fn project_credential(&self, credential: CredentialId) -> Result<ProjectCredential> {
        self.check_storage_health()?;
        let tx = self.db.begin_read()?;
        require_lifecycle_read(&tx)?;
        let table = tx.open_table(PROJECT_CREDENTIALS)?;
        let value = table
            .get(credential.as_bytes().as_slice())?
            .ok_or_else(|| Error::Invalid("project credential is not reserved".into()))?;
        let result = decode_project_credential(value.value())?;
        if result.credential() != credential {
            return Err(Error::Integrity(
                "project credential index does not match its key".into(),
            ));
        }
        Ok(result)
    }

    pub fn enrollment_receipt(
        &self,
        domain: DomainId,
        enrollment: EnrollmentId,
    ) -> Result<ContentId> {
        self.check_storage_health()?;
        let tx = self.db.begin_read()?;
        require_lifecycle_read(&tx)?;
        let table = tx.open_table(ENROLLMENT_CHALLENGES)?;
        let key = challenge_key(domain, enrollment);
        let value = table
            .get(key.as_slice())?
            .ok_or_else(|| Error::Invalid("enrollment challenge is not retained".into()))?;
        let bytes = value
            .value()
            .try_into()
            .map_err(|_| Error::Integrity("invalid enrollment receipt length".into()))?;
        Ok(ContentId::from_bytes(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{
        crypto::{MemorySigner, Signer},
        enrollment::{
            ENROLLMENT_PROFILE, EnrollmentCeremony, EnrollmentChallenge, EnrollmentPurpose,
            SignedEnrollmentChallenge,
        },
        policy::{Permission, SignedControlRecord},
    };
    use crate::{BranchBinding, BranchId, ProjectId, UserId};

    struct Fixture {
        directory: tempfile::TempDir,
        repo: Repository,
        anchor: TrustAnchor,
        policy: PolicyState,
        root: MemorySigner,
    }
    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let project = ProjectId::from_bytes([1; 16]);
            let repo = Repository::create(directory.path().join("repo"), project).unwrap();
            repo.enable_authority_journal().unwrap();
            let root = MemorySigner::from_seed([2; 32]);
            let anchor =
                TrustAnchor::new(project, DomainId::from_bytes([3; 16]), root.public_key());
            repo.register_authority(anchor.clone()).unwrap();
            repo.enable_signed_realization(&[BranchBinding {
                name: "main".into(),
                branch: BranchId::from_bytes([4; 16]),
                domain: anchor.domain(),
            }])
            .unwrap();
            Self {
                directory,
                repo,
                policy: PolicyState::new(anchor.clone()),
                anchor,
                root,
            }
        }
        fn append(&mut self, change: ControlChange) -> SignedControlRecord {
            let record = signed(&self.policy, &mut self.root, change);
            self.repo
                .append_control(&self.anchor, self.policy.head(), record.clone())
                .unwrap();
            self.policy.apply(record.clone()).unwrap();
            record
        }
        fn strict(&mut self) {
            let activation = signed(
                &self.policy,
                &mut self.root,
                ControlChange::RequireCredentialProofs,
            );
            self.repo
                .enable_credential_lifecycle(std::slice::from_ref(&activation))
                .unwrap();
            self.policy.apply(activation).unwrap();
        }
    }
    fn control_key(domain: DomainId, sequence: u64) -> [u8; 24] {
        let mut key = [0; 24];
        key[..16].copy_from_slice(domain.as_bytes());
        key[16..].copy_from_slice(&sequence.to_be_bytes());
        key
    }
    fn actor(n: u8) -> Subject {
        Subject::User(UserId::from_bytes([n; 16]))
    }
    fn node(n: u8) -> NodeId {
        NodeId::from_bytes([n; 16])
    }
    fn signed(
        policy: &PolicyState,
        root: &mut MemorySigner,
        change: ControlChange,
    ) -> SignedControlRecord {
        let body = policy.prepare_control(change, root.public_key().credential_id());
        let confirmation = body.digest().unwrap();
        SignedControlRecord::sign_record(body, root, confirmation).unwrap()
    }
    #[allow(clippy::too_many_arguments)]
    fn ceremony(
        policy: &PolicyState,
        root: &mut MemorySigner,
        key: &mut MemorySigner,
        subject: Subject,
        device: NodeId,
        purpose: EnrollmentPurpose,
        id: u8,
        endorser: Option<&mut dyn Signer>,
    ) -> ControlChange {
        let body = EnrollmentChallenge {
            profile: ENROLLMENT_PROFILE,
            project: policy.project(),
            domain: policy.domain(),
            anchor: policy.anchor_head(),
            policy: policy.head(),
            id: EnrollmentId::from_bytes([id; 16]),
            subject,
            public_key: key.public_key(),
            device,
            permissions: vec![Permission::Edit],
            purpose,
            issuer: root.public_key().credential_id(),
        };
        let confirmation = body.digest().unwrap();
        let challenge = SignedEnrollmentChallenge::sign(body, root, confirmation).unwrap();
        ControlChange::CredentialLifecycle {
            ceremony: Box::new(EnrollmentCeremony::sign(challenge, key, endorser).unwrap()),
        }
    }
    fn second(f: &Fixture, n: u8) -> (TrustAnchor, PolicyState, MemorySigner) {
        let root = MemorySigner::from_seed([n; 32]);
        let anchor = TrustAnchor::new(
            f.anchor.project(),
            DomainId::from_bytes([n; 16]),
            root.public_key(),
        );
        let mut root = root;
        let mut policy = PolicyState::new(anchor.clone());
        if schema::read_profile(&f.repo.db.begin_read().unwrap())
            .unwrap()
            .has_credential_lifecycle()
        {
            let activation = signed(&policy, &mut root, ControlChange::RequireCredentialProofs);
            f.repo
                .register_lifecycle_authority(anchor.clone(), activation.clone())
                .unwrap();
            policy.apply(activation).unwrap();
        } else {
            f.repo.register_authority(anchor.clone()).unwrap();
        }
        (anchor, policy, root)
    }

    #[test]
    fn uncertain_storage_cannot_acknowledge_lifecycle_activation_retry() {
        let mut f = Fixture::new();
        let activation = signed(
            &f.policy,
            &mut f.root,
            ControlChange::RequireCredentialProofs,
        );
        f.repo
            .enable_credential_lifecycle(std::slice::from_ref(&activation))
            .unwrap();
        let captures = f.repo.db.capture_count();
        f.repo.db.force_uncertain_for_test();
        assert!(matches!(
            f.repo.enable_credential_lifecycle(&[activation]),
            Err(Error::StorageUncertain(_))
        ));
        assert!(matches!(
            f.repo
                .find_project_credential(f.anchor.root().credential_id()),
            Err(Error::StorageUncertain(_))
        ));
        assert_eq!(f.repo.db.capture_count(), captures);
    }

    #[test]
    fn credential_migration_capture_is_deferred_atomic_and_not_republished_on_retry() {
        let mut f = Fixture::new();
        let activation = signed(
            &f.policy,
            &mut f.root,
            ControlChange::RequireCredentialProofs,
        );
        let head = activation.id().unwrap();
        let before = f.repo.db.capture_count();
        let prepared = f
            .repo
            .prepare_credential_lifecycle(std::slice::from_ref(&activation))
            .unwrap();
        assert_eq!(f.repo.db.capture_count(), before);
        drop(prepared);
        assert_eq!(f.repo.db.capture_count(), before);
        assert_eq!(
            f.repo.profile().unwrap(),
            crate::RepositoryProfile::SignedRealization
        );
        let prepared = f
            .repo
            .prepare_credential_lifecycle(std::slice::from_ref(&activation))
            .unwrap();
        prepared.commit().unwrap();
        assert_eq!(f.repo.db.capture_count(), before + 1);
        let capture = f.repo.db.last_capture().unwrap();
        assert_eq!(capture.creates, 2);
        assert_eq!(capture.sets, 3);
        assert_eq!(capture.records, capture.creates + capture.sets);
        assert_eq!(
            f.repo.profile().unwrap(),
            crate::RepositoryProfile::CredentialLifecycle
        );
        assert_eq!(
            f.repo
                .project_credential(f.root.public_key().credential_id())
                .unwrap()
                .binding,
            ProjectCredentialBinding::AuthorityRoot
        );
        assert_eq!(
            f.repo
                .authority_policy_snapshot(&f.anchor, None)
                .unwrap()
                .head(),
            head
        );
        f.repo
            .enable_credential_lifecycle(std::slice::from_ref(&activation))
            .unwrap();
        assert_eq!(f.repo.db.capture_count(), before + 1);
        assert_eq!(f.repo.head("main").unwrap(), None);
    }

    #[test]
    fn upgrade_preserves_legacy_records_and_reserves_revoked_credentials() {
        let mut f = Fixture::new();
        let user = MemorySigner::from_seed([5; 32]);
        let record = f.append(ControlChange::Enroll {
            subject: actor(6),
            public_key: user.public_key(),
            permissions: vec![Permission::Edit],
        });
        f.append(ControlChange::Revoke {
            credential: user.public_key().credential_id(),
        });
        let old_head = f.policy.head();
        let before = {
            let tx = f.repo.db.begin_read().unwrap();
            tx.open_table(CONTROLS)
                .unwrap()
                .get(control_key(f.anchor.domain(), 1).as_slice())
                .unwrap()
                .unwrap()
                .value()
                .to_vec()
        };
        f.strict();
        assert_eq!(
            f.repo
                .project_credential(user.public_key().credential_id())
                .unwrap()
                .binding,
            ProjectCredentialBinding::Subject {
                subject: actor(6),
                device: None
            }
        );
        assert_eq!(
            f.repo
                .append_control(&f.anchor, record.record.previous, record)
                .unwrap(),
            decode_control(&before).unwrap().id().unwrap()
        );
        let tx = f.repo.db.begin_read().unwrap();
        assert_eq!(
            schema::read_profile(&tx).unwrap(),
            Profile::CredentialLifecycle
        );
        assert_eq!(
            tx.open_table(CONTROLS)
                .unwrap()
                .get(control_key(f.anchor.domain(), 1).as_slice())
                .unwrap()
                .unwrap()
                .value(),
            before
        );
        drop(tx);
        assert_ne!(f.policy.head(), old_head);
        assert!(
            f.policy
                .records()
                .iter()
                .any(|record| record.id().unwrap() == old_head)
        );
        f.repo.enable_authority_journal().unwrap();
        f.repo.enable_credential_lifecycle(&[]).unwrap();
        let path = f.directory.path().join("repo");
        drop(f.repo);
        let reopened = Repository::open(path).unwrap();
        assert_eq!(
            reopened
                .project_credential(user.public_key().credential_id())
                .unwrap()
                .binding,
            ProjectCredentialBinding::Subject {
                subject: actor(6),
                device: None
            }
        );
    }

    #[test]
    fn conflicting_historical_subjects_abort_upgrade_without_new_tables() {
        let mut f = Fixture::new();
        let key = MemorySigner::from_seed([8; 32]);
        f.append(ControlChange::Enroll {
            subject: actor(9),
            public_key: key.public_key(),
            permissions: vec![Permission::Edit],
        });
        f.append(ControlChange::Revoke {
            credential: key.public_key().credential_id(),
        });
        let (anchor, mut policy, mut root) = second(&f, 10);
        let record = signed(
            &policy,
            &mut root,
            ControlChange::Enroll {
                subject: Subject::Node(node(11)),
                public_key: key.public_key(),
                permissions: vec![Permission::Connect],
            },
        );
        f.repo
            .append_control(&anchor, policy.head(), record.clone())
            .unwrap();
        policy.apply(record).unwrap();
        let first = signed(
            &f.policy,
            &mut f.root,
            ControlChange::RequireCredentialProofs,
        );
        let second = signed(&policy, &mut root, ControlChange::RequireCredentialProofs);
        assert!(
            f.repo
                .enable_credential_lifecycle(&[first, second])
                .unwrap_err()
                .to_string()
                .contains("conflicting permanent")
        );
        let tx = f.repo.db.begin_read().unwrap();
        assert_eq!(schema::read_profile(&tx).unwrap(), Profile::Realization);
        assert!(tx.open_table(PROJECT_CREDENTIALS).is_err());
        assert!(tx.open_table(ENROLLMENT_CHALLENGES).is_err());
    }

    #[test]
    fn historical_authority_root_and_user_collision_aborts_upgrade() {
        let mut f = Fixture::new();
        let mut key = MemorySigner::from_seed([12; 32]);
        f.append(ControlChange::Enroll {
            subject: actor(13),
            public_key: key.public_key(),
            permissions: vec![Permission::Edit],
        });
        f.repo
            .register_authority(TrustAnchor::new(
                f.anchor.project(),
                DomainId::from_bytes([14; 16]),
                key.public_key(),
            ))
            .unwrap();
        let first = signed(
            &f.policy,
            &mut f.root,
            ControlChange::RequireCredentialProofs,
        );
        let other = PolicyState::new(TrustAnchor::new(
            f.anchor.project(),
            DomainId::from_bytes([14; 16]),
            key.public_key(),
        ));
        let second = signed(&other, &mut key, ControlChange::RequireCredentialProofs);
        assert!(
            f.repo
                .enable_credential_lifecycle(&[first, second])
                .unwrap_err()
                .to_string()
                .contains("conflicting permanent")
        );
        assert_eq!(
            schema::read_profile(&f.repo.db.begin_read().unwrap()).unwrap(),
            Profile::Realization
        );
    }

    #[test]
    fn strict_profile_rejects_new_legacy_enrollment_and_unknown_device_rebinding() {
        let mut f = Fixture::new();
        let mut key = MemorySigner::from_seed([15; 32]);
        f.append(ControlChange::Enroll {
            subject: actor(16),
            public_key: key.public_key(),
            permissions: vec![Permission::Edit],
        });
        f.strict();
        let record = signed(
            &f.policy,
            &mut f.root,
            ControlChange::Enroll {
                subject: actor(17),
                public_key: MemorySigner::from_seed([18; 32]).public_key(),
                permissions: vec![Permission::Edit],
            },
        );
        assert!(
            f.repo
                .append_control(&f.anchor, f.policy.head(), record)
                .is_err()
        );
        let (anchor, policy, mut root) = second(&f, 19);
        let change = ceremony(
            &policy,
            &mut root,
            &mut key,
            actor(16),
            node(20),
            EnrollmentPurpose::FirstEnrollment,
            21,
            None,
        );
        let record = signed(&policy, &mut root, change);
        assert!(
            f.repo
                .append_control(&anchor, policy.head(), record)
                .is_err()
        );
        assert!(
            f.repo
                .enrollment_receipt(anchor.domain(), EnrollmentId::from_bytes([21; 16]))
                .is_err()
        );
        assert_eq!(
            f.repo
                .project_credential(key.public_key().credential_id())
                .unwrap()
                .binding,
            ProjectCredentialBinding::Subject {
                subject: actor(16),
                device: None
            }
        );
    }

    #[test]
    fn reservations_check_roots_in_both_registration_orders() {
        let mut f = Fixture::new();
        f.strict();
        let mut key = MemorySigner::from_seed([22; 32]);
        let change = ceremony(
            &f.policy,
            &mut f.root,
            &mut key,
            actor(23),
            node(24),
            EnrollmentPurpose::FirstEnrollment,
            25,
            None,
        );
        f.append(change);
        let collision_anchor = TrustAnchor::new(
            f.anchor.project(),
            DomainId::from_bytes([26; 16]),
            key.public_key(),
        );
        let collision_policy = PolicyState::new(collision_anchor.clone());
        let collision_activation = signed(
            &collision_policy,
            &mut key,
            ControlChange::RequireCredentialProofs,
        );
        assert!(
            f.repo
                .register_lifecycle_authority(collision_anchor, collision_activation)
                .unwrap_err()
                .to_string()
                .contains("conflicting permanent")
        );
        let (_, _, mut other_root) = second(&f, 27);
        let change = ceremony(
            &f.policy,
            &mut f.root,
            &mut other_root,
            actor(28),
            node(29),
            EnrollmentPurpose::FirstEnrollment,
            30,
            None,
        );
        let record = signed(&f.policy, &mut f.root, change);
        assert!(
            f.repo
                .append_control(&f.anchor, f.policy.head(), record)
                .is_err()
        );
        assert!(
            f.repo
                .enrollment_receipt(f.anchor.domain(), EnrollmentId::from_bytes([30; 16]))
                .is_err()
        );
    }

    #[test]
    fn same_subject_and_device_cross_domain_is_allowed_but_conflicts_are_atomic() {
        let mut f = Fixture::new();
        f.strict();
        let mut key = MemorySigner::from_seed([31; 32]);
        let change = ceremony(
            &f.policy,
            &mut f.root,
            &mut key,
            actor(32),
            node(33),
            EnrollmentPurpose::FirstEnrollment,
            34,
            None,
        );
        f.append(change);
        let (anchor, mut policy, mut root) = second(&f, 35);
        let change = ceremony(
            &policy,
            &mut root,
            &mut key,
            actor(32),
            node(33),
            EnrollmentPurpose::FirstEnrollment,
            36,
            None,
        );
        let record = signed(&policy, &mut root, change);
        f.repo
            .append_control(&anchor, policy.head(), record.clone())
            .unwrap();
        policy.apply(record).unwrap();
        for (seed, subject, device) in [(37, actor(38), node(33)), (39, actor(32), node(40))] {
            let (anchor, policy, mut root) = second(&f, seed);
            let change = ceremony(
                &policy,
                &mut root,
                &mut key,
                subject,
                device,
                EnrollmentPurpose::FirstEnrollment,
                41,
                None,
            );
            let record = signed(&policy, &mut root, change);
            assert!(
                f.repo
                    .append_control(&anchor, policy.head(), record)
                    .is_err()
            );
            assert!(
                f.repo
                    .enrollment_receipt(anchor.domain(), EnrollmentId::from_bytes([41; 16]))
                    .is_err()
            );
        }
    }

    #[test]
    fn rotation_is_atomic_and_exact_receipt_survives_later_revocation() {
        let mut f = Fixture::new();
        f.strict();
        let mut old = MemorySigner::from_seed([42; 32]);
        let change = ceremony(
            &f.policy,
            &mut f.root,
            &mut old,
            actor(43),
            node(44),
            EnrollmentPurpose::FirstEnrollment,
            45,
            None,
        );
        f.append(change);
        let mut fresh = MemorySigner::from_seed([46; 32]);
        let change = ceremony(
            &f.policy,
            &mut f.root,
            &mut fresh,
            actor(43),
            node(44),
            EnrollmentPurpose::Rotation {
                previous: old.public_key().credential_id(),
            },
            47,
            Some(&mut old),
        );
        let rotation = f.append(change);
        assert!(
            f.policy
                .binding(old.public_key().credential_id())
                .unwrap()
                .revoked_at
                .is_some()
        );
        assert!(
            f.policy
                .binding(fresh.public_key().credential_id())
                .unwrap()
                .revoked_at
                .is_none()
        );
        f.append(ControlChange::Revoke {
            credential: fresh.public_key().credential_id(),
        });
        let id = rotation.id().unwrap();
        assert_eq!(
            f.repo
                .append_control_with_checkpoint(
                    &f.anchor,
                    Some(f.policy.head()),
                    rotation.record.previous,
                    rotation.clone()
                )
                .unwrap(),
            id
        );
        assert_eq!(
            f.repo
                .enrollment_receipt(f.anchor.domain(), EnrollmentId::from_bytes([47; 16]))
                .unwrap(),
            id
        );
        assert!(
            f.repo
                .append_control_with_checkpoint(
                    &f.anchor,
                    Some(ContentId::hash(b"unknown")),
                    rotation.record.previous,
                    rotation
                )
                .is_err()
        );
        assert!(matches!(
            f.repo
                .project_credential(old.public_key().credential_id())
                .unwrap()
                .binding,
            ProjectCredentialBinding::Subject { .. }
        ));
    }

    #[test]
    fn conflicting_rotation_does_not_revoke_old_key_or_consume_challenge() {
        let mut f = Fixture::new();
        f.strict();
        let mut old = MemorySigner::from_seed([48; 32]);
        let change = ceremony(
            &f.policy,
            &mut f.root,
            &mut old,
            actor(49),
            node(50),
            EnrollmentPurpose::FirstEnrollment,
            51,
            None,
        );
        f.append(change);
        let (anchor, policy, mut root) = second(&f, 52);
        let mut fresh = MemorySigner::from_seed([53; 32]);
        let change = ceremony(
            &policy,
            &mut root,
            &mut fresh,
            actor(54),
            node(55),
            EnrollmentPurpose::FirstEnrollment,
            56,
            None,
        );
        f.repo
            .append_control(&anchor, policy.head(), signed(&policy, &mut root, change))
            .unwrap();
        let change = ceremony(
            &f.policy,
            &mut f.root,
            &mut fresh,
            actor(49),
            node(50),
            EnrollmentPurpose::Rotation {
                previous: old.public_key().credential_id(),
            },
            57,
            Some(&mut old),
        );
        let record = signed(&f.policy, &mut f.root, change);
        assert!(
            f.repo
                .append_control(&f.anchor, f.policy.head(), record)
                .is_err()
        );
        assert!(
            f.repo
                .enrollment_receipt(f.anchor.domain(), EnrollmentId::from_bytes([57; 16]))
                .is_err()
        );
        // A new valid control proves failed speculative policy state was not cached.
        f.append(ControlChange::SetPermissions {
            credential: old.public_key().credential_id(),
            permissions: vec![Permission::Edit],
        });
        assert!(
            f.policy
                .binding(old.public_key().credential_id())
                .unwrap()
                .revoked_at
                .is_none()
        );
    }

    #[test]
    fn concurrent_cross_domain_assignments_commit_only_one_subject() {
        let mut f = Fixture::new();
        f.strict();
        let (anchor2, policy2, mut root2) = second(&f, 58);
        let mut key1 = MemorySigner::from_seed([59; 32]);
        let mut key2 = MemorySigner::from_seed([59; 32]);
        let change1 = ceremony(
            &f.policy,
            &mut f.root,
            &mut key1,
            actor(60),
            node(61),
            EnrollmentPurpose::FirstEnrollment,
            62,
            None,
        );
        let change2 = ceremony(
            &policy2,
            &mut root2,
            &mut key2,
            actor(63),
            node(64),
            EnrollmentPurpose::FirstEnrollment,
            65,
            None,
        );
        let record1 = signed(&f.policy, &mut f.root, change1);
        let record2 = signed(&policy2, &mut root2, change2);
        std::thread::scope(|scope| {
            let a = scope.spawn(|| f.repo.append_control(&f.anchor, f.policy.head(), record1));
            let b = scope.spawn(|| f.repo.append_control(&anchor2, policy2.head(), record2));
            assert_ne!(a.join().unwrap().is_ok(), b.join().unwrap().is_ok());
        });
        let tx = f.repo.db.begin_read().unwrap();
        assert_eq!(
            tx.open_table(ENROLLMENT_CHALLENGES).unwrap().len().unwrap(),
            1
        );
    }

    #[test]
    fn recovery_after_revocation_preserves_original_revocation_and_history() {
        let mut f = Fixture::new();
        f.strict();
        let mut old = MemorySigner::from_seed([67; 32]);
        let change = ceremony(
            &f.policy,
            &mut f.root,
            &mut old,
            actor(68),
            node(69),
            EnrollmentPurpose::FirstEnrollment,
            70,
            None,
        );
        let enrollment = f.append(change);
        let revoke = f.append(ControlChange::Revoke {
            credential: old.public_key().credential_id(),
        });
        let mut fresh = MemorySigner::from_seed([71; 32]);
        let change = ceremony(
            &f.policy,
            &mut f.root,
            &mut fresh,
            actor(68),
            node(72),
            EnrollmentPurpose::Recovery {
                previous: old.public_key().credential_id(),
            },
            73,
            None,
        );
        f.append(change);
        assert_eq!(
            f.policy
                .binding(old.public_key().credential_id())
                .unwrap()
                .revoked_at,
            Some(revoke.id().unwrap())
        );
        assert_eq!(
            f.policy
                .binding(fresh.public_key().credential_id())
                .unwrap()
                .subject,
            actor(68)
        );
        assert_eq!(
            f.repo
                .append_control(&f.anchor, enrollment.record.previous, enrollment.clone())
                .unwrap(),
            enrollment.id().unwrap()
        );
    }

    #[test]
    fn lifecycle_controls_cannot_be_written_or_replayed_under_old_profile() {
        let mut f = Fixture::new();
        let mut key = MemorySigner::from_seed([74; 32]);
        let change = ceremony(
            &f.policy,
            &mut f.root,
            &mut key,
            actor(75),
            node(76),
            EnrollmentPurpose::FirstEnrollment,
            77,
            None,
        );
        let record = signed(&f.policy, &mut f.root, change);
        assert!(
            f.repo
                .append_control(&f.anchor, f.policy.head(), record.clone())
                .is_err()
        );
        f.strict();
        let change = ceremony(
            &f.policy,
            &mut f.root,
            &mut key,
            actor(75),
            node(76),
            EnrollmentPurpose::FirstEnrollment,
            77,
            None,
        );
        let record = signed(&f.policy, &mut f.root, change);
        f.repo
            .append_control(&f.anchor, f.policy.head(), record.clone())
            .unwrap();
        // The entry is warm, but a downgraded profile cannot reuse that cache.
        let tx = f.repo.db.begin_write().unwrap();
        tx.delete_table(PROJECT_CREDENTIALS).unwrap();
        tx.delete_table(ENROLLMENT_CHALLENGES).unwrap();
        tx.open_table(META)
            .unwrap()
            .insert("format", crate::repository::FORMAT_V3)
            .unwrap();
        tx.commit().unwrap();
        assert!(f.repo.register_authority(f.anchor.clone()).is_err());
        assert!(
            f.repo
                .append_control(&f.anchor, record.record.previous, record)
                .is_err()
        );
    }

    #[test]
    fn exact_lifecycle_ack_checks_retained_registry_and_challenge_in_actual_writer() {
        let mut f = Fixture::new();
        f.strict();
        let mut key = MemorySigner::from_seed([78; 32]);
        let change = ceremony(
            &f.policy,
            &mut f.root,
            &mut key,
            actor(79),
            node(80),
            EnrollmentPurpose::FirstEnrollment,
            81,
            None,
        );
        let record = f.append(change);
        let tx = f.repo.db.begin_write().unwrap();
        tx.open_table(ENROLLMENT_CHALLENGES)
            .unwrap()
            .insert(
                challenge_key(f.anchor.domain(), EnrollmentId::from_bytes([81; 16])).as_slice(),
                ContentId::hash(b"forged").as_bytes().as_slice(),
            )
            .unwrap();
        tx.commit().unwrap();
        assert!(
            f.repo
                .append_control(&f.anchor, record.record.previous, record)
                .is_err()
        );
    }

    #[test]
    fn migration_requires_complete_unique_fresh_signed_activation_set() {
        let mut f = Fixture::new();
        let (_, policy2, mut root2) = second(&f, 82);
        let stale = signed(
            &f.policy,
            &mut f.root,
            ControlChange::RequireCredentialProofs,
        );
        let other = signed(&policy2, &mut root2, ControlChange::RequireCredentialProofs);
        f.append(ControlChange::Enroll {
            subject: actor(83),
            public_key: MemorySigner::from_seed([84; 32]).public_key(),
            permissions: vec![Permission::Edit],
        });
        for set in [
            vec![],
            vec![stale.clone()],
            vec![stale.clone(), stale.clone()],
            vec![stale, other.clone()],
        ] {
            assert!(f.repo.enable_credential_lifecycle(&set).is_err());
            assert_eq!(
                schema::read_profile(&f.repo.db.begin_read().unwrap()).unwrap(),
                Profile::Realization
            );
        }
        let fresh = signed(
            &f.policy,
            &mut f.root,
            ControlChange::RequireCredentialProofs,
        );
        f.repo
            .enable_credential_lifecycle(&[fresh.clone(), other.clone()])
            .unwrap();
        f.repo.enable_credential_lifecycle(&[fresh, other]).unwrap();
        assert!(f.repo.register_authority(f.anchor.clone()).is_ok());
    }

    #[test]
    fn new_lifecycle_domain_registration_requires_and_retains_exact_activation() {
        let mut f = Fixture::new();
        f.strict();
        let mut root = MemorySigner::from_seed([85; 32]);
        let anchor = TrustAnchor::new(
            f.anchor.project(),
            DomainId::from_bytes([86; 16]),
            root.public_key(),
        );
        assert!(f.repo.register_authority(anchor.clone()).is_err());
        let mut policy = PolicyState::new(anchor.clone());
        let marker = signed(&policy, &mut root, ControlChange::RequireCredentialProofs);
        let id = marker.id().unwrap();
        assert_eq!(
            f.repo
                .register_lifecycle_authority(anchor.clone(), marker.clone())
                .unwrap(),
            id
        );
        policy.apply(marker.clone()).unwrap();
        let mut key = MemorySigner::from_seed([87; 32]);
        let change = ceremony(
            &policy,
            &mut root,
            &mut key,
            actor(88),
            node(89),
            EnrollmentPurpose::FirstEnrollment,
            90,
            None,
        );
        let enrollment = signed(&policy, &mut root, change);
        f.repo
            .append_control(&anchor, policy.head(), enrollment.clone())
            .unwrap();
        policy.apply(enrollment).unwrap();
        assert_eq!(
            f.repo
                .register_lifecycle_authority(anchor.clone(), marker)
                .unwrap(),
            id
        );
        assert_eq!(f.repo.register_authority(anchor).unwrap(), policy.head());
    }

    #[test]
    fn exact_retry_rejects_forged_postactivation_realization_policy_but_keeps_old_success() {
        use crate::edit::{EditPackage, ReadExpectation};
        use crate::identity::action::{ActionBody, Operation, SigningIntent, sign_action};
        use crate::{
            ActionId, Change, CommitRequest, ElementId, Limits, RealizationContext, SessionId,
            SignedEditRequest, TransactionId,
        };
        let mut f = Fixture::new();
        let mut key = MemorySigner::from_seed([91; 32]);
        f.append(ControlChange::Enroll {
            subject: actor(92),
            public_key: key.public_key(),
            permissions: vec![Permission::Edit],
        });
        let element = ElementId::from_bytes([93; 16]);
        let package = EditPackage {
            project: f.anchor.project(),
            branch: BranchId::from_bytes([4; 16]),
            request: CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([94; 16]),
                expected_head: None,
                message: "Preserved legacy signed edit".into(),
                changes: vec![Change {
                    element,
                    expected: None,
                    value: Some(b"before activation".to_vec()),
                }],
            },
            reads: vec![ReadExpectation {
                element,
                expected: None,
            }],
            resources: vec![],
        };
        let action = sign_action(
            ActionBody {
                version: 1,
                profile: 1,
                project: f.anchor.project(),
                domain: f.anchor.domain(),
                id: ActionId::from_bytes([95; 16]),
                actor: actor(92),
                credential: key.public_key().credential_id(),
                node: node(96),
                session: SessionId::from_bytes([97; 16]),
                policy: f.policy.head(),
                claimed_timestamp: None,
                sources: vec![],
                operation: Operation::Edit(package.edit_intent(Limits::default()).unwrap()),
            },
            &mut key,
            SigningIntent::Routine,
        )
        .unwrap();
        let request = SignedEditRequest { action, package };
        let receipt = f
            .repo
            .realize_edit(
                RealizationContext {
                    anchor: &f.anchor,
                    remembered_policy: Some(f.policy.head()),
                    expected_policy: f.policy.head(),
                },
                &request,
            )
            .unwrap();
        f.strict();
        let context = || RealizationContext {
            anchor: &f.anchor,
            remembered_policy: Some(f.policy.head()),
            expected_policy: f.policy.head(),
        };
        let retry = f.repo.realize_edit(context(), &request).unwrap();
        assert!(retry.replayed);
        assert_eq!(retry.revision, receipt.revision);
        let tx = f.repo.db.begin_write().unwrap();
        let mut table = tx
            .open_table(crate::realization_store::EDIT_REALIZATIONS)
            .unwrap();
        let mut row_key = [0; 32];
        row_key[..16].copy_from_slice(f.anchor.domain().as_bytes());
        row_key[16..].copy_from_slice(request.action.body.id.as_bytes());
        let mut stored = {
            let row = table.get(row_key.as_slice()).unwrap().unwrap();
            crate::realization_verification::decode_realization(row.value()).unwrap()
        };
        stored.realized_policy = f.policy.head();
        let bytes = serde_json::to_vec(&stored).unwrap();
        table.insert(row_key.as_slice(), bytes.as_slice()).unwrap();
        drop(table);
        tx.commit().unwrap();
        assert!(f.repo.realize_edit(context(), &request).is_err());
        assert_eq!(f.repo.head("main").unwrap(), Some(receipt.revision));
    }

    #[test]
    fn reservation_encoding_rejects_unknown_fields_and_noncanonical_bytes() {
        let reservation = ProjectCredential {
            public_key: MemorySigner::from_seed([66; 32]).public_key(),
            binding: ProjectCredentialBinding::AuthorityRoot,
        };
        let bytes = reservation.canonical_bytes().unwrap();
        assert_eq!(decode_project_credential(&bytes).unwrap(), reservation);
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        value["unexpected"] = serde_json::json!(true);
        assert!(decode_project_credential(&serde_json::to_vec(&value).unwrap()).is_err());
        let mut spaces = bytes;
        spaces.push(b' ');
        assert!(decode_project_credential(&spaces).is_err());
    }
    #[test]
    fn optional_project_lookup_distinguishes_valid_legacy_profiles_from_registry_absence() {
        let directory = tempfile::tempdir().unwrap();
        let repo = Repository::create(
            directory.path().join("draft"),
            ProjectId::from_bytes([101; 16]),
        )
        .unwrap();
        let credential = MemorySigner::from_seed([102; 32])
            .public_key()
            .credential_id();
        assert_eq!(repo.find_project_credential(credential).unwrap(), None);
        assert!(repo.project_credential(credential).is_err());
        repo.enable_authority_journal().unwrap();
        assert_eq!(repo.find_project_credential(credential).unwrap(), None);
        let f = Fixture::new();
        // Known per-domain declarations are not invented global reservations.
        assert_eq!(
            f.repo
                .find_project_credential(f.root.public_key().credential_id())
                .unwrap(),
            None
        );
        assert!(
            f.repo
                .project_credential(f.root.public_key().credential_id())
                .is_err()
        );
    }
    #[test]
    fn optional_project_lookup_is_read_only_and_returns_exact_public_binding() {
        let mut f = Fixture::new();
        f.strict();
        let mut user = MemorySigner::from_seed([103; 32]);
        let change = ceremony(
            &f.policy,
            &mut f.root,
            &mut user,
            actor(104),
            node(105),
            EnrollmentPurpose::FirstEnrollment,
            106,
            None,
        );
        f.append(change);
        let mut before = Vec::new();
        f.repo
            .write_backup(&mut before, crate::MaintenanceLimits::default())
            .unwrap();
        let root = f
            .repo
            .find_project_credential(f.root.public_key().credential_id())
            .unwrap()
            .unwrap();
        assert_eq!(root.binding, ProjectCredentialBinding::AuthorityRoot);
        let expected = ProjectCredential {
            public_key: user.public_key(),
            binding: ProjectCredentialBinding::Subject {
                subject: actor(104),
                device: Some(node(105)),
            },
        };
        assert_eq!(
            f.repo
                .find_project_credential(user.public_key().credential_id())
                .unwrap(),
            Some(expected)
        );
        assert_eq!(
            f.repo
                .find_project_credential(
                    MemorySigner::from_seed([107; 32])
                        .public_key()
                        .credential_id()
                )
                .unwrap(),
            None
        );
        let mut after = Vec::new();
        f.repo
            .write_backup(&mut after, crate::MaintenanceLimits::default())
            .unwrap();
        assert_eq!(before, after);
    }
    #[test]
    fn optional_project_lookup_rejects_malformed_and_mismatched_target_reservations() {
        let mut f = Fixture::new();
        f.strict();
        let credential = f.root.public_key().credential_id();
        let wrong = ProjectCredential {
            public_key: MemorySigner::from_seed([108; 32]).public_key(),
            binding: ProjectCredentialBinding::AuthorityRoot,
        };
        for bytes in [b"{".to_vec(), wrong.canonical_bytes().unwrap()] {
            let tx = f.repo.db.begin_write().unwrap();
            tx.open_table(PROJECT_CREDENTIALS)
                .unwrap()
                .insert(credential.as_bytes().as_slice(), bytes.as_slice())
                .unwrap();
            tx.commit().unwrap();
            assert!(matches!(
                f.repo.find_project_credential(credential),
                Err(Error::Integrity(_))
            ));
        }
    }
    #[test]
    fn optional_project_lookup_never_turns_unknown_or_partial_profiles_into_absence() {
        let mut f = Fixture::new();
        f.strict();
        let missing = MemorySigner::from_seed([109; 32])
            .public_key()
            .credential_id();
        let tx = f.repo.db.raw_write_for_test().unwrap();
        tx.open_table(META)
            .unwrap()
            .insert("format", b"unknown-future-profile".as_slice())
            .unwrap();
        tx.commit().unwrap();
        assert!(f.repo.find_project_credential(missing).is_err());
        let tx = f.repo.db.raw_write_for_test().unwrap();
        tx.open_table(META)
            .unwrap()
            .insert("format", FORMAT_V4)
            .unwrap();
        tx.delete_table(PROJECT_CREDENTIALS).unwrap();
        tx.commit().unwrap();
        assert!(f.repo.find_project_credential(missing).is_err());
        let tx = f.repo.db.raw_write_for_test().unwrap();
        assert!(tx.list_tables().unwrap().all(|table| {
            use redb::TableHandle;
            table.name() != "project_credentials"
        }));
    }
}
