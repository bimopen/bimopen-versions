// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Typed signed intent. Historical attribution and present-policy eligibility
//! are separate checks; neither is a shared consensus receipt.
//!
//! Profile 1 uses fixed-width big-endian integers, raw identifiers, explicit
//! tags, and length-prefixed ordered provenance. JSON is only a transport view.
//! A confirmation proves that the signed envelope contains the exact requested
//! content binding. It cannot prove human presence or a trustworthy user interface.

use super::crypto::{CryptoError, Signature, Signer};
use super::policy::{Permission, PolicyError, PolicyState, Subject};
use crate::{ActionId, BranchId, ContentId, CredentialId, DomainId, NodeId, ProjectId, SessionId};
use serde::{Deserialize, Serialize};

pub const ACTION_VERSION: u16 = 1;
pub const CANONICAL_PROFILE: u16 = 1;
pub const MAX_PROVENANCE_SOURCES: usize = 256;
const BODY_DOMAIN: &[u8] = b"bimv/action-body/v1\0";
const SIGNATURE_DOMAIN: &[u8] = b"bimv/signed-action/v1\0";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditIntent {
    pub branch: BranchId,
    pub observed_base: ContentId,
    pub read_set: ContentId,
    pub change_set: ContentId,
    pub resource_root: ContentId,
}

/// Exact immutable integration context. The validation root identifies the
/// results being approved, while the profile identifies their interpretation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalContext {
    pub source_branch: BranchId,
    pub destination_branch: BranchId,
    pub source_revision: ContentId,
    pub destination_revision: ContentId,
    pub merge_base: ContentId,
    pub candidate_revision: ContentId,
    pub validation_profile: ContentId,
    pub validation_root: ContentId,
}

/// A recipient's signed attribution for importing one immutable review event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommentImportContext {
    pub review: crate::TransactionId,
    pub review_branch: BranchId,
    pub opening: ContentId,
    pub observed_head: ContentId,
    pub source_revision: ContentId,
    pub source_action: ActionId,
    pub source_content: ContentId,
    pub import_transaction: crate::TransactionId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Operation {
    Edit(EditIntent),
    Merge(ApprovalContext),
    /// Reapplication is a new signed intent. Original actions remain immutable
    /// and must appear in the envelope's nonempty provenance source list.
    Rebase(EditIntent),
    Approve(ApprovalContext),
    Comment {
        content_root: ContentId,
        anchor_root: ContentId,
    },
    Deliver {
        revision: ContentId,
        base_revision: ContentId,
        manifest_root: ContentId,
        validation_root: ContentId,
    },
    Publish {
        branch: BranchId,
        observed_base: ContentId,
        revision: ContentId,
        manifest_root: ContentId,
        validation_root: ContentId,
    },
    Import {
        branch: BranchId,
        observed_base: ContentId,
        source_snapshot: ContentId,
        source_bundle: Option<ContentId>,
        identity_mapping: ContentId,
        change_set: ContentId,
        resource_root: ContentId,
    },
    CommentImport(CommentImportContext),
    CommentAttachment(CommentImportContext),
    WorkerResult {
        job: ContentId,
        input_root: ContentId,
        engine_profile: ContentId,
        output_root: ContentId,
        validation_root: ContentId,
    },
}

impl Operation {
    pub fn permission(&self) -> Permission {
        match self {
            Self::Edit(_) => Permission::Edit,
            Self::Merge(_) => Permission::Merge,
            Self::Rebase(_) => Permission::Rebase,
            Self::Approve(_) => Permission::Approve,
            Self::Comment { .. } => Permission::Comment,
            Self::Deliver { .. } => Permission::Deliver,
            Self::Publish { .. } => Permission::Publish,
            Self::Import { .. } => Permission::Import,
            Self::CommentImport(_) | Self::CommentAttachment(_) => Permission::Import,
            Self::WorkerResult { .. } => Permission::Compute,
        }
    }

    pub fn requires_confirmation(&self) -> bool {
        matches!(
            self,
            Self::Merge(_)
                | Self::Rebase(_)
                | Self::Approve(_)
                | Self::Deliver { .. }
                | Self::Publish { .. }
                | Self::CommentImport(_)
                | Self::CommentAttachment(_)
        )
    }

    fn encode(&self, out: &mut Vec<u8>) {
        // Action-kind tags are independent of the policy permission namespace.
        match self {
            Self::Edit(edit) => {
                out.push(1);
                encode_edit(out, edit);
            }
            Self::Merge(context) => {
                out.push(2);
                encode_context(out, context);
            }
            Self::Rebase(edit) => {
                out.push(3);
                encode_edit(out, edit);
            }
            Self::Approve(context) => {
                out.push(4);
                encode_context(out, context);
            }
            Self::Comment {
                content_root,
                anchor_root,
            } => {
                out.push(5);
                roots(out, &[*content_root, *anchor_root]);
            }
            Self::Deliver {
                revision,
                base_revision,
                manifest_root,
                validation_root,
            } => {
                out.push(6);
                roots(
                    out,
                    &[*revision, *base_revision, *manifest_root, *validation_root],
                );
            }
            Self::Publish {
                branch,
                observed_base,
                revision,
                manifest_root,
                validation_root,
            } => {
                out.push(7);
                out.extend_from_slice(branch.as_bytes());
                roots(
                    out,
                    &[*observed_base, *revision, *manifest_root, *validation_root],
                );
            }
            Self::Import {
                branch,
                observed_base,
                source_snapshot,
                source_bundle,
                identity_mapping,
                change_set,
                resource_root,
            } => {
                out.push(8);
                out.extend_from_slice(branch.as_bytes());
                roots(out, &[*observed_base, *source_snapshot]);
                match source_bundle {
                    Some(id) => {
                        out.push(1);
                        roots(out, &[*id]);
                    }
                    None => out.push(0),
                }
                roots(out, &[*identity_mapping, *change_set, *resource_root]);
            }
            Self::CommentImport(context) | Self::CommentAttachment(context) => {
                out.push(if matches!(self, Self::CommentImport(_)) {
                    10
                } else {
                    11
                });
                out.extend_from_slice(context.review.as_bytes());
                out.extend_from_slice(context.review_branch.as_bytes());
                out.extend_from_slice(context.import_transaction.as_bytes());
                out.extend_from_slice(context.source_action.as_bytes());
                roots(
                    out,
                    &[
                        context.opening,
                        context.observed_head,
                        context.source_revision,
                        context.source_content,
                    ],
                );
            }
            Self::WorkerResult {
                job,
                input_root,
                engine_profile,
                output_root,
                validation_root,
            } => {
                out.push(9);
                roots(
                    out,
                    &[
                        *job,
                        *input_root,
                        *engine_profile,
                        *output_root,
                        *validation_root,
                    ],
                );
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionBody {
    #[serde(deserialize_with = "deserialize_version")]
    pub version: u16,
    #[serde(deserialize_with = "deserialize_profile")]
    pub profile: u16,
    pub project: ProjectId,
    pub domain: DomainId,
    pub id: ActionId,
    pub actor: Subject,
    pub credential: CredentialId,
    /// Signed origin claims; independently authenticating the transport's node
    /// and session remains the responsibility of its authenticated channel.
    pub node: NodeId,
    pub session: SessionId,
    pub policy: ContentId,
    /// Untrusted wall-clock claim, never a revocation or admission authority.
    pub claimed_timestamp: Option<i64>,
    /// Ascending, unique content hashes of immutable signed source envelopes.
    #[serde(deserialize_with = "deserialize_sources")]
    pub sources: Vec<ContentId>,
    pub operation: Operation,
}

impl ActionBody {
    pub fn validate(&self) -> Result<(), ActionError> {
        if self.version != ACTION_VERSION || self.profile != CANONICAL_PROFILE {
            return Err(ActionError::Invalid(
                "unsupported action version or canonical profile".into(),
            ));
        }
        if self.sources.len() > MAX_PROVENANCE_SOURCES
            || self.sources.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(ActionError::Invalid(
                "provenance must be bounded, unique, and ascending".into(),
            ));
        }
        if matches!(self.operation, Operation::Rebase(_)) && self.sources.is_empty() {
            return Err(ActionError::Invalid(
                "reapplication requires preserved source action references".into(),
            ));
        }
        if let Operation::CommentImport(context) | Operation::CommentAttachment(context) =
            &self.operation
        {
            let mut required = vec![context.source_content, context.source_revision];
            required.sort_unstable();
            required.dedup();
            if self.sources != required {
                return Err(ActionError::Invalid(
                    "comment import must link its exact source revision and signed content".into(),
                ));
            }
        }
        match (&self.actor, &self.operation) {
            (Subject::User(_), Operation::WorkerResult { .. }) => {
                return Err(ActionError::Invalid(
                    "worker results require a node or service identity".into(),
                ));
            }
            (Subject::User(_), _)
            | (Subject::Node(_) | Subject::Service(_), Operation::WorkerResult { .. }) => {}
            _ => {
                return Err(ActionError::Invalid(
                    "this authored operation requires a user identity".into(),
                ));
            }
        }
        if let Operation::Merge(context) | Operation::Approve(context) = &self.operation
            && context.source_branch == context.destination_branch
        {
            return Err(ActionError::Invalid(
                "integration requires distinct source and destination branches".into(),
            ));
        }
        Ok(())
    }

    pub fn canonical_bytes(&self) -> Result<Vec<u8>, ActionError> {
        self.validate()?;
        let mut out = Vec::with_capacity(512 + self.sources.len() * 32);
        out.extend_from_slice(BODY_DOMAIN);
        out.extend_from_slice(&self.version.to_be_bytes());
        out.extend_from_slice(&self.profile.to_be_bytes());
        out.extend_from_slice(self.project.as_bytes());
        out.extend_from_slice(self.domain.as_bytes());
        out.extend_from_slice(self.id.as_bytes());
        match self.actor {
            Subject::User(id) => {
                out.push(1);
                out.extend_from_slice(id.as_bytes());
            }
            Subject::Node(id) => {
                out.push(2);
                out.extend_from_slice(id.as_bytes());
            }
            Subject::Service(id) => {
                out.push(3);
                out.extend_from_slice(id.as_bytes());
            }
        }
        out.extend_from_slice(self.credential.as_bytes());
        out.extend_from_slice(self.node.as_bytes());
        out.extend_from_slice(self.session.as_bytes());
        out.extend_from_slice(self.policy.as_bytes());
        match self.claimed_timestamp {
            Some(value) => {
                out.push(1);
                out.extend_from_slice(&value.to_be_bytes());
            }
            None => out.push(0),
        }
        out.extend_from_slice(&(self.sources.len() as u16).to_be_bytes());
        for id in &self.sources {
            out.extend_from_slice(id.as_bytes());
        }
        self.operation.encode(&mut out);
        Ok(out)
    }

    pub fn digest(&self) -> Result<ContentId, ActionError> {
        Ok(ContentId::hash(&self.canonical_bytes()?))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedAction {
    pub body: ActionBody,
    pub confirmation: Option<ContentId>,
    pub signature: Signature,
}

impl SignedAction {
    /// Hash of the exact immutable signed envelope, including confirmation and
    /// signature. This identifies provenance, rather than its logical action ID.
    pub fn content_id(&self) -> Result<ContentId, ActionError> {
        let mut bytes = b"bimv/signed-action-content/v1\0".to_vec();
        bytes.extend_from_slice(&signing_bytes(&self.body, self.confirmation)?);
        bytes.extend_from_slice(self.signature.as_bytes());
        Ok(ContentId::hash(&bytes))
    }
}

/// An explicit request from the caller, bound to an already inspected body.
/// This does not assert that the caller is a human or has a secure display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigningIntent {
    Routine,
    ExplicitConfirmation { body_digest: ContentId },
}

/// Serializable diagnostic report, not a transferable admission capability.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct VerifiedAction {
    pub action: ActionId,
    pub body_digest: ContentId,
    pub actor: Subject,
    pub credential: CredentialId,
    pub signing_policy: ContentId,
    pub permission: Permission,
}

/// Serializable result of a local policy eligibility check, not shared admission.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AdmittedAction {
    pub historical: VerifiedAction,
    pub current_policy: ContentId,
}

#[derive(Debug, thiserror::Error)]
pub enum ActionError {
    #[error("invalid action: {0}")]
    Invalid(String),
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    #[error(transparent)]
    Policy(#[from] PolicyError),
}

pub fn sign_action(
    body: ActionBody,
    signer: &mut impl Signer,
    intent: SigningIntent,
) -> Result<SignedAction, ActionError> {
    body.validate()?;
    let public_key = signer.public_key();
    if public_key.credential_id() != body.credential {
        return Err(ActionError::Invalid(
            "signer does not match the claimed credential".into(),
        ));
    }
    let confirmation = match intent {
        SigningIntent::Routine => None,
        SigningIntent::ExplicitConfirmation { body_digest } => Some(body_digest),
    };
    let bytes = signing_bytes(&body, confirmation)?;
    let signature = signer.sign(&bytes)?;
    public_key.verify(&bytes, &signature)?;
    Ok(SignedAction {
        body,
        confirmation,
        signature,
    })
}

/// Verifies identity and permission at the exact retained signing checkpoint.
/// The caller must authenticate the policy's anchor and chain independently.
/// This does not assert current permission, freshness, or shared admission.
pub fn verify_action(
    action: &SignedAction,
    signing_policy: &PolicyState,
) -> Result<VerifiedAction, ActionError> {
    validate_scope(&action.body, signing_policy)?;
    if action.body.policy != signing_policy.head() {
        return Err(ActionError::Invalid(
            "signing policy checkpoint mismatch".into(),
        ));
    }
    let bytes = signing_bytes(&action.body, action.confirmation)?;
    let authorization = signing_policy.authorize(
        action.body.credential,
        action.body.actor,
        action.body.operation.permission(),
    )?;
    if signing_policy
        .binding(action.body.credential)
        .and_then(|binding| binding.device)
        .is_some_and(|device| device != action.body.node)
    {
        return Err(ActionError::Invalid(
            "action node differs from the credential's attested device".into(),
        ));
    }
    authorization.public_key.verify(&bytes, &action.signature)?;
    Ok(VerifiedAction {
        action: action.body.id,
        body_digest: action.body.digest()?,
        actor: action.body.actor,
        credential: action.body.credential,
        signing_policy: signing_policy.head(),
        permission: action.body.operation.permission(),
    })
}

/// Supplemental realized-checkpoint device guard. After signed proof-mode
/// activation, a realization requires the credential's exact attested device.
/// This does not verify signatures, scope, actor, permission, chronology or
/// admission; callers must perform those checks against the same checkpoint.
pub fn require_realization_device(
    action: &SignedAction,
    policy: &PolicyState,
) -> Result<(), ActionError> {
    if policy.credential_proofs_required()
        && policy
            .binding(action.body.credential)
            .and_then(|binding| binding.device)
            != Some(action.body.node)
    {
        return Err(ActionError::Invalid("realization requires the credential's exact attested device after signed proof-mode activation".into()));
    }
    Ok(())
}

/// Re-evaluates a historically attributable action against the explicitly
/// supplied current checkpoint. Wall-clock claims cannot bypass revocation.
/// The caller still owns consensus ordering, exact branch preconditions, object
/// closure, and validation. No publication or quorum receipt is created here.
pub fn check_admission(
    action: &SignedAction,
    signing_policy: &PolicyState,
    current_policy: &PolicyState,
) -> Result<AdmittedAction, ActionError> {
    let historical = verify_action(action, signing_policy)?;
    validate_scope(&action.body, current_policy)?;
    if !current_policy.extends(signing_policy) {
        return Err(ActionError::Invalid(
            "current policy does not extend the signing policy history".into(),
        ));
    }
    let current = current_policy.authorize(
        action.body.credential,
        action.body.actor,
        action.body.operation.permission(),
    )?;
    let original = signing_policy.authorize(
        action.body.credential,
        action.body.actor,
        action.body.operation.permission(),
    )?;
    if current.public_key != original.public_key {
        return Err(ActionError::Invalid(
            "credential public key changed between policy checkpoints".into(),
        ));
    }
    Ok(AdmittedAction {
        historical,
        current_policy: current_policy.head(),
    })
}

/// Approval reuse is valid only for the identical immutable candidate context.
/// Signature and policy checks remain required and are intentionally separate.
pub fn check_approval_context(
    action: &SignedAction,
    expected: &ApprovalContext,
) -> Result<(), ActionError> {
    action.body.validate()?;
    match &action.body.operation {
        Operation::Approve(actual) if actual == expected => {
            signing_bytes(&action.body, action.confirmation)?;
            Ok(())
        }
        Operation::Approve(_) => Err(ActionError::Invalid(
            "approval candidate or validation context changed".into(),
        )),
        _ => Err(ActionError::Invalid("action is not an approval".into())),
    }
}

fn validate_scope(body: &ActionBody, policy: &PolicyState) -> Result<(), ActionError> {
    body.validate()?;
    if body.project != policy.project() || body.domain != policy.domain() {
        return Err(ActionError::Invalid(
            "action project or authority domain mismatch".into(),
        ));
    }
    Ok(())
}

fn signing_bytes(
    body: &ActionBody,
    confirmation: Option<ContentId>,
) -> Result<Vec<u8>, ActionError> {
    let canonical = body.canonical_bytes()?;
    match confirmation {
        Some(digest) if digest != ContentId::hash(&canonical) => {
            return Err(ActionError::Invalid(
                "explicit confirmation does not match the action body".into(),
            ));
        }
        None if body.operation.requires_confirmation() => {
            return Err(ActionError::Invalid(
                "operation requires an explicit content-bound confirmation".into(),
            ));
        }
        _ => {}
    }
    let mut bytes = Vec::with_capacity(SIGNATURE_DOMAIN.len() + canonical.len() + 33);
    bytes.extend_from_slice(SIGNATURE_DOMAIN);
    bytes.extend_from_slice(&canonical);
    match confirmation {
        Some(digest) => {
            bytes.push(1);
            bytes.extend_from_slice(digest.as_bytes());
        }
        None => bytes.push(0),
    }
    Ok(bytes)
}

fn roots(out: &mut Vec<u8>, ids: &[ContentId]) {
    for id in ids {
        out.extend_from_slice(id.as_bytes());
    }
}
fn encode_edit(out: &mut Vec<u8>, edit: &EditIntent) {
    out.extend_from_slice(edit.branch.as_bytes());
    roots(
        out,
        &[
            edit.observed_base,
            edit.read_set,
            edit.change_set,
            edit.resource_root,
        ],
    );
}
fn encode_context(out: &mut Vec<u8>, context: &ApprovalContext) {
    out.extend_from_slice(context.source_branch.as_bytes());
    out.extend_from_slice(context.destination_branch.as_bytes());
    roots(
        out,
        &[
            context.source_revision,
            context.destination_revision,
            context.merge_base,
            context.candidate_revision,
            context.validation_profile,
            context.validation_root,
        ],
    );
}

fn deserialize_version<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u16, D::Error> {
    let version = u16::deserialize(deserializer)?;
    if version != ACTION_VERSION {
        return Err(serde::de::Error::custom("unsupported action version"));
    }
    Ok(version)
}
fn deserialize_profile<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u16, D::Error> {
    let profile = u16::deserialize(deserializer)?;
    if profile != CANONICAL_PROFILE {
        return Err(serde::de::Error::custom("unsupported canonical profile"));
    }
    Ok(profile)
}
fn deserialize_sources<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ContentId>, D::Error> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = Vec<ContentId>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("bounded ascending unique signed source content IDs")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> Result<Self::Value, A::Error> {
            let mut sources = Vec::new();
            while let Some(source) = sequence.next_element::<ContentId>()? {
                if sources.len() == MAX_PROVENANCE_SOURCES
                    || sources.last().is_some_and(|last| *last >= source)
                {
                    return Err(serde::de::Error::custom("invalid bounded provenance order"));
                }
                sources.push(source);
            }
            Ok(sources)
        }
    }
    deserializer.deserialize_seq(Visitor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::crypto::MemorySigner;
    use crate::identity::policy::{ControlChange, TrustAnchor};
    use crate::{ServiceId, UserId};

    fn confirmed_control(
        policy: &PolicyState,
        change: ControlChange,
        signer: &mut impl Signer,
    ) -> Result<super::super::policy::SignedControlRecord, PolicyError> {
        let digest = policy
            .prepare_control(change.clone(), signer.public_key().credential_id())
            .digest()?;
        policy.create_control(change, signer, digest)
    }

    fn root(value: u8) -> ContentId {
        ContentId::from_bytes([value; 32])
    }
    fn user() -> Subject {
        Subject::User(UserId::from_bytes([3; 16]))
    }
    fn fixture(
        subject: Subject,
        permissions: Vec<Permission>,
    ) -> (PolicyState, MemorySigner, MemorySigner) {
        let mut root_signer = MemorySigner::from_seed([1; 32]);
        let signer = MemorySigner::from_seed([2; 32]);
        let mut policy = PolicyState::new(TrustAnchor::new(
            ProjectId::from_bytes([1; 16]),
            DomainId::from_bytes([2; 16]),
            root_signer.public_key(),
        ));
        let enrollment = confirmed_control(
            &policy,
            ControlChange::Enroll {
                subject,
                public_key: signer.public_key(),
                permissions,
            },
            &mut root_signer,
        )
        .unwrap();
        policy.apply(enrollment).unwrap();
        (policy, signer, root_signer)
    }
    fn edit() -> EditIntent {
        EditIntent {
            branch: BranchId::from_bytes([4; 16]),
            observed_base: root(5),
            read_set: root(6),
            change_set: root(7),
            resource_root: root(8),
        }
    }
    fn context() -> ApprovalContext {
        ApprovalContext {
            source_branch: BranchId::from_bytes([4; 16]),
            destination_branch: BranchId::from_bytes([5; 16]),
            source_revision: root(6),
            destination_revision: root(7),
            merge_base: root(8),
            candidate_revision: root(9),
            validation_profile: root(10),
            validation_root: root(11),
        }
    }
    fn body(policy: &PolicyState, signer: &impl Signer, operation: Operation) -> ActionBody {
        ActionBody {
            version: ACTION_VERSION,
            profile: CANONICAL_PROFILE,
            project: policy.project(),
            domain: policy.domain(),
            id: ActionId::from_bytes([9; 16]),
            actor: user(),
            credential: signer.public_key().credential_id(),
            node: NodeId::from_bytes([10; 16]),
            session: SessionId::from_bytes([11; 16]),
            policy: policy.head(),
            claimed_timestamp: Some(i64::MAX),
            sources: vec![],
            operation,
        }
    }
    fn confirmed(body: ActionBody, signer: &mut impl Signer) -> SignedAction {
        let body_digest = body.digest().unwrap();
        sign_action(
            body,
            signer,
            SigningIntent::ExplicitConfirmation { body_digest },
        )
        .unwrap()
    }

    #[test]
    fn routine_edit_has_historical_and_current_policy_evidence() {
        let (policy, mut signer, _) = fixture(user(), vec![Permission::Edit]);
        let action = sign_action(
            body(&policy, &signer, Operation::Edit(edit())),
            &mut signer,
            SigningIntent::Routine,
        )
        .unwrap();
        let historical = verify_action(&action, &policy).unwrap();
        assert_eq!(historical.actor, user());
        assert_eq!(historical.signing_policy, policy.head());
        assert_eq!(
            check_admission(&action, &policy, &policy)
                .unwrap()
                .historical,
            historical
        );
        assert_eq!(
            action,
            serde_json::from_str(&serde_json::to_string(&action).unwrap()).unwrap()
        );
    }

    #[test]
    fn tampering_scope_actor_origin_checkpoint_kind_and_roots_fails() {
        let (policy, mut signer, _) = fixture(user(), Permission::ALL.to_vec());
        let action = sign_action(
            body(&policy, &signer, Operation::Edit(edit())),
            &mut signer,
            SigningIntent::Routine,
        )
        .unwrap();
        let mut variants = vec![];
        let mut changed = action.clone();
        changed.body.project = ProjectId::from_bytes([99; 16]);
        variants.push(changed);
        let mut changed = action.clone();
        changed.body.domain = DomainId::from_bytes([99; 16]);
        variants.push(changed);
        let mut changed = action.clone();
        changed.body.actor = Subject::User(UserId::from_bytes([99; 16]));
        variants.push(changed);
        let mut changed = action.clone();
        changed.body.node = NodeId::from_bytes([99; 16]);
        variants.push(changed);
        let mut changed = action.clone();
        changed.body.session = SessionId::from_bytes([99; 16]);
        variants.push(changed);
        let mut changed = action.clone();
        changed.body.policy = root(99);
        variants.push(changed);
        let mut changed = action.clone();
        changed.body.claimed_timestamp = None;
        variants.push(changed);
        let mut changed = action.clone();
        changed.body.sources = vec![root(99)];
        variants.push(changed);
        let mut changed = action.clone();
        changed.body.operation = Operation::Comment {
            content_root: root(7),
            anchor_root: root(8),
        };
        variants.push(changed);
        let mut changed = action.clone();
        changed.body.operation = Operation::Edit(EditIntent {
            read_set: root(99),
            ..edit()
        });
        variants.push(changed);
        for changed in variants {
            assert!(verify_action(&changed, &policy).is_err());
        }
    }

    #[test]
    fn valid_signature_cannot_claim_other_users_attribution() {
        let (policy, mut signer, _) = fixture(user(), vec![Permission::Edit]);
        let mut forged_body = body(&policy, &signer, Operation::Edit(edit()));
        forged_body.actor = Subject::User(UserId::from_bytes([77; 16]));
        let forged = sign_action(forged_body, &mut signer, SigningIntent::Routine).unwrap();
        assert!(matches!(
            verify_action(&forged, &policy),
            Err(ActionError::Policy(_))
        ));
        let mut wrong_signer = MemorySigner::from_seed([55; 32]);
        assert!(
            sign_action(
                body(&policy, &signer, Operation::Edit(edit())),
                &mut wrong_signer,
                SigningIntent::Routine
            )
            .is_err()
        );
    }

    #[test]
    fn current_revocation_does_not_erase_historical_signature() {
        let (historical, mut signer, mut root_signer) = fixture(user(), vec![Permission::Edit]);
        let action = sign_action(
            body(&historical, &signer, Operation::Edit(edit())),
            &mut signer,
            SigningIntent::Routine,
        )
        .unwrap();
        let mut current = historical.clone();
        let revoke = confirmed_control(
            &current,
            ControlChange::Revoke {
                credential: signer.public_key().credential_id(),
            },
            &mut root_signer,
        )
        .unwrap();
        current.apply(revoke).unwrap();
        assert!(verify_action(&action, &historical).is_ok());
        assert!(matches!(
            check_admission(&action, &historical, &current),
            Err(ActionError::Policy(PolicyError::Revoked))
        ));
        assert!(verify_action(&action, &current).is_err());
        assert!(verify_action(&action, &historical).is_ok());
    }

    #[test]
    fn current_permission_removal_blocks_old_intent_without_clock_exceptions() {
        let (historical, mut signer, mut root_signer) =
            fixture(user(), vec![Permission::Edit, Permission::Comment]);
        let action = sign_action(
            body(&historical, &signer, Operation::Edit(edit())),
            &mut signer,
            SigningIntent::Routine,
        )
        .unwrap();
        let mut current = historical.clone();
        let change = confirmed_control(
            &current,
            ControlChange::SetPermissions {
                credential: signer.public_key().credential_id(),
                permissions: vec![Permission::Comment],
            },
            &mut root_signer,
        )
        .unwrap();
        current.apply(change).unwrap();
        assert!(verify_action(&action, &historical).is_ok());
        assert!(check_admission(&action, &historical, &current).is_err());
    }

    #[test]
    fn sensitive_operations_require_exact_signed_confirmation() {
        let (policy, mut signer, _) = fixture(user(), Permission::ALL.to_vec());
        let operations = [
            Operation::Approve(context()),
            Operation::Merge(context()),
            Operation::Rebase(edit()),
            Operation::Deliver {
                revision: root(1),
                base_revision: root(2),
                manifest_root: root(3),
                validation_root: root(4),
            },
            Operation::Publish {
                branch: edit().branch,
                observed_base: root(1),
                revision: root(2),
                manifest_root: root(3),
                validation_root: root(4),
            },
            Operation::CommentImport(CommentImportContext {
                review: crate::TransactionId::from_bytes([12; 16]),
                review_branch: BranchId::from_bytes([13; 16]),
                opening: root(19),
                observed_head: root(15),
                source_revision: root(15),
                source_action: ActionId::from_bytes([16; 16]),
                source_content: root(17),
                import_transaction: crate::TransactionId::from_bytes([18; 16]),
            }),
        ];
        for operation in operations {
            let mut body = body(&policy, &signer, operation);
            body.sources = vec![root(99)];
            if let Operation::CommentImport(context) = &body.operation {
                body.sources = vec![context.source_content, context.source_revision];
                body.sources.sort_unstable();
                body.sources.dedup();
            }
            assert!(sign_action(body.clone(), &mut signer, SigningIntent::Routine).is_err());
            assert!(
                sign_action(
                    body.clone(),
                    &mut signer,
                    SigningIntent::ExplicitConfirmation {
                        body_digest: root(88)
                    }
                )
                .is_err()
            );
            let action = confirmed(body, &mut signer);
            assert!(verify_action(&action, &policy).is_ok());
            let mut changed = action.clone();
            changed.confirmation = None;
            assert!(verify_action(&changed, &policy).is_err());
            let mut changed = action;
            changed.confirmation = Some(root(88));
            assert!(verify_action(&changed, &policy).is_err());
        }
        let body = body(&policy, &signer, Operation::Edit(edit()));
        let mut action = confirmed(body, &mut signer);
        // Optional confirmations are signed too, even on routine operations.
        action.confirmation = None;
        assert!(matches!(
            verify_action(&action, &policy),
            Err(ActionError::Crypto(_))
        ));
    }

    #[test]
    fn comment_import_action_binds_exact_sources_and_recipient_head() {
        let (policy, mut signer, _) = fixture(user(), vec![Permission::Import]);
        let source_revision = root(21);
        let source_content = root(22);
        let context = CommentImportContext {
            review: crate::TransactionId::from_bytes([23; 16]),
            review_branch: BranchId::from_bytes([24; 16]),
            opening: root(25),
            observed_head: root(26),
            source_revision,
            source_action: ActionId::from_bytes([27; 16]),
            source_content,
            import_transaction: crate::TransactionId::from_bytes([28; 16]),
        };
        let mut action_body = body(&policy, &signer, Operation::CommentImport(context));
        action_body.sources = vec![source_revision, source_content];
        action_body.sources.sort_unstable();
        assert!(action_body.operation.requires_confirmation());
        assert!(
            sign_action(
                action_body.clone(),
                &mut signer,
                SigningIntent::ExplicitConfirmation {
                    body_digest: action_body.digest().unwrap(),
                },
            )
            .is_ok()
        );

        let mut missing = action_body.clone();
        missing.sources.clear();
        assert!(missing.validate().is_err());
        let mut substituted = action_body;
        substituted.sources[0] = root(29);
        substituted.sources.sort_unstable();
        assert!(substituted.validate().is_err());
    }

    #[test]
    fn reapplication_preserves_original_and_requires_new_signature() {
        let (policy, mut signer, _) = fixture(user(), vec![Permission::Edit, Permission::Rebase]);
        let original = sign_action(
            body(&policy, &signer, Operation::Edit(edit())),
            &mut signer,
            SigningIntent::Routine,
        )
        .unwrap();
        let original_content = original.content_id().unwrap();
        let mut reapplied_body = body(
            &policy,
            &signer,
            Operation::Rebase(EditIntent {
                observed_base: root(90),
                ..edit()
            }),
        );
        assert!(reapplied_body.validate().is_err());
        reapplied_body.sources = vec![original_content];
        reapplied_body.id = ActionId::from_bytes([12; 16]);
        let mut reapplied = confirmed(reapplied_body, &mut signer);
        assert!(verify_action(&reapplied, &policy).is_ok());
        assert_ne!(reapplied.content_id().unwrap(), original_content);
        reapplied.body.operation = Operation::Rebase(EditIntent {
            observed_base: root(91),
            ..edit()
        });
        assert!(verify_action(&reapplied, &policy).is_err());
        // Even refreshing the confirmation digest cannot refresh the signature.
        reapplied.confirmation = Some(reapplied.body.digest().unwrap());
        assert!(matches!(
            verify_action(&reapplied, &policy),
            Err(ActionError::Crypto(_))
        ));
        assert!(verify_action(&original, &policy).is_ok());
        assert_eq!(original.content_id().unwrap(), original_content);
    }

    #[test]
    fn approval_cannot_survive_any_context_change() {
        let (policy, mut signer, _) = fixture(user(), vec![Permission::Approve]);
        let original_context = context();
        let action = confirmed(
            body(
                &policy,
                &signer,
                Operation::Approve(original_context.clone()),
            ),
            &mut signer,
        );
        assert!(check_approval_context(&action, &original_context).is_ok());
        let mut changes = vec![];
        let mut changed = original_context.clone();
        changed.source_branch = BranchId::from_bytes([99; 16]);
        changes.push(changed);
        let mut changed = original_context.clone();
        changed.destination_branch = BranchId::from_bytes([99; 16]);
        changes.push(changed);
        let mut changed = original_context.clone();
        changed.source_revision = root(99);
        changes.push(changed);
        let mut changed = original_context.clone();
        changed.destination_revision = root(99);
        changes.push(changed);
        let mut changed = original_context.clone();
        changed.merge_base = root(99);
        changes.push(changed);
        let mut changed = original_context.clone();
        changed.candidate_revision = root(99);
        changes.push(changed);
        let mut changed = original_context.clone();
        changed.validation_profile = root(99);
        changes.push(changed);
        let mut changed = original_context.clone();
        changed.validation_root = root(99);
        changes.push(changed);
        for changed in changes {
            assert!(check_approval_context(&action, &changed).is_err());
            let mut tampered = action.clone();
            tampered.body.operation = Operation::Approve(changed);
            tampered.confirmation = Some(tampered.body.digest().unwrap());
            assert!(verify_action(&tampered, &policy).is_err());
        }
        let edit = sign_action(
            body(&policy, &signer, Operation::Edit(edit())),
            &mut signer,
            SigningIntent::Routine,
        )
        .unwrap();
        assert!(check_approval_context(&edit, &original_context).is_err());
    }

    #[test]
    fn node_and_service_workers_cannot_impersonate_users() {
        let worker = Operation::WorkerResult {
            job: root(1),
            input_root: root(2),
            engine_profile: root(3),
            output_root: root(4),
            validation_root: root(5),
        };
        for subject in [
            Subject::Node(NodeId::from_bytes([10; 16])),
            Subject::Service(ServiceId::from_bytes([12; 16])),
        ] {
            let (policy, mut signer, _) = fixture(subject, vec![Permission::Compute]);
            let mut body = body(&policy, &signer, worker.clone());
            body.actor = subject;
            let action = sign_action(body.clone(), &mut signer, SigningIntent::Routine).unwrap();
            assert!(verify_action(&action, &policy).is_ok());
            body.operation = Operation::Approve(context());
            assert!(body.validate().is_err());
            body.operation = Operation::Edit(edit());
            assert!(body.validate().is_err());
        }
        let (policy, signer, _) = fixture(user(), vec![Permission::Compute]);
        assert!(body(&policy, &signer, worker).validate().is_err());
    }

    #[test]
    fn strict_decoding_bounds_version_and_structure() {
        let (policy, signer, _) = fixture(user(), vec![Permission::Edit]);
        let original = body(&policy, &signer, Operation::Edit(edit()));
        let encoded = serde_json::to_value(&original).unwrap();
        let mut invalid = vec![];
        let mut changed = encoded.clone();
        changed["unknown"] = true.into();
        invalid.push(changed);
        let mut changed = encoded.clone();
        changed["version"] = 2.into();
        invalid.push(changed);
        let mut changed = encoded.clone();
        changed["profile"] = 2.into();
        invalid.push(changed);
        let mut changed = encoded.clone();
        changed["actor"]["unknown"] = true.into();
        invalid.push(changed);
        let mut changed = encoded.clone();
        changed["operation"]["unknown"] = true.into();
        invalid.push(changed);
        let mut changed = encoded.clone();
        changed["operation"]["data"]["unknown"] = true.into();
        invalid.push(changed);
        let mut changed = encoded.clone();
        changed["project"] = "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF".into();
        invalid.push(changed);
        let mut changed = encoded.clone();
        changed["sources"] = serde_json::json!([root(1), root(1)]);
        invalid.push(changed);
        let mut changed = encoded.clone();
        changed["sources"] = serde_json::json!([root(2), root(1)]);
        invalid.push(changed);
        let mut changed = encoded.clone();
        changed["sources"] = serde_json::to_value(
            (0..=MAX_PROVENANCE_SOURCES)
                .map(|i| {
                    let mut bytes = [0; 32];
                    bytes[30..].copy_from_slice(&(i as u16).to_be_bytes());
                    ContentId::from_bytes(bytes)
                })
                .collect::<Vec<_>>(),
        )
        .unwrap();
        invalid.push(changed);
        for changed in invalid {
            assert!(serde_json::from_value::<ActionBody>(changed).is_err());
        }
        let mut unsupported = original.clone();
        unsupported.version = 2;
        assert!(unsupported.canonical_bytes().is_err());
        let mut duplicate = original.clone();
        duplicate.sources = vec![root(1), root(1)];
        assert!(duplicate.canonical_bytes().is_err());
        let mut excessive = original;
        excessive.sources = vec![root(1); MAX_PROVENANCE_SOURCES + 1];
        assert!(excessive.canonical_bytes().is_err());
    }

    #[test]
    fn canonical_encoding_preserves_large_integers_and_ignores_json_key_order() {
        let (policy, signer, _) = fixture(user(), vec![Permission::Edit]);
        let mut original = body(&policy, &signer, Operation::Edit(edit()));
        original.id = ActionId::from_bytes([255; 16]);
        original.claimed_timestamp = Some(i64::MAX);
        let json = serde_json::to_value(&original).unwrap();
        let decoded: ActionBody = serde_json::from_value(json).unwrap();
        assert_eq!(
            decoded.canonical_bytes().unwrap(),
            original.canonical_bytes().unwrap()
        );
        assert!(
            original
                .canonical_bytes()
                .unwrap()
                .windows(8)
                .any(|w| w == i64::MAX.to_be_bytes())
        );
        assert!(
            original
                .canonical_bytes()
                .unwrap()
                .windows(16)
                .any(|w| w == [255; 16])
        );
        original.claimed_timestamp = Some(i64::MIN);
        assert_ne!(original.digest().unwrap(), decoded.digest().unwrap());
    }

    #[test]
    fn every_operation_has_a_distinct_canonical_kind() {
        let (policy, signer, _) = fixture(user(), Permission::ALL.to_vec());
        let operations = [
            Operation::Edit(edit()),
            Operation::Rebase(edit()),
            Operation::Merge(context()),
            Operation::Approve(context()),
            Operation::Comment {
                content_root: root(1),
                anchor_root: root(2),
            },
            Operation::Deliver {
                revision: root(1),
                base_revision: root(2),
                manifest_root: root(3),
                validation_root: root(4),
            },
            Operation::Publish {
                branch: edit().branch,
                observed_base: root(1),
                revision: root(2),
                manifest_root: root(3),
                validation_root: root(4),
            },
            Operation::Import {
                branch: edit().branch,
                observed_base: root(1),
                source_snapshot: root(2),
                source_bundle: None,
                identity_mapping: root(3),
                change_set: root(4),
                resource_root: root(5),
            },
            Operation::CommentImport(CommentImportContext {
                review: crate::TransactionId::from_bytes([12; 16]),
                review_branch: BranchId::from_bytes([13; 16]),
                opening: root(19),
                observed_head: root(15),
                source_revision: root(15),
                source_action: ActionId::from_bytes([16; 16]),
                source_content: root(17),
                import_transaction: crate::TransactionId::from_bytes([18; 16]),
            }),
        ];
        let mut digests = std::collections::BTreeSet::new();
        for operation in operations {
            let mut action = body(&policy, &signer, operation);
            action.sources = vec![root(99)];
            if let Operation::CommentImport(context) = &action.operation {
                action.sources = vec![context.source_revision, context.source_content];
                action.sources.sort_unstable();
                action.sources.dedup();
            }
            assert!(digests.insert(action.digest().unwrap()));
        }
        let mut import = body(
            &policy,
            &signer,
            Operation::Import {
                branch: edit().branch,
                observed_base: root(1),
                source_snapshot: root(2),
                source_bundle: None,
                identity_mapping: root(3),
                change_set: root(4),
                resource_root: root(5),
            },
        );
        let without_bundle = import.digest().unwrap();
        if let Operation::Import { source_bundle, .. } = &mut import.operation {
            *source_bundle = Some(root(0));
        }
        assert_ne!(without_bundle, import.digest().unwrap());
    }
    #[test]
    fn admission_rejects_rollback_forks_and_replaced_trust_anchor() {
        let (earlier, mut signer, mut root_signer) = fixture(user(), vec![Permission::Edit]);
        let mut signing_policy = earlier.clone();
        let change = confirmed_control(
            &signing_policy,
            ControlChange::SetPermissions {
                credential: signer.public_key().credential_id(),
                permissions: vec![Permission::Edit, Permission::Comment],
            },
            &mut root_signer,
        )
        .unwrap();
        signing_policy.apply(change).unwrap();
        let action = sign_action(
            body(&signing_policy, &signer, Operation::Edit(edit())),
            &mut signer,
            SigningIntent::Routine,
        )
        .unwrap();
        assert!(verify_action(&action, &signing_policy).is_ok());
        assert!(check_admission(&action, &signing_policy, &earlier).is_err());
        let mut fork = earlier;
        let change = confirmed_control(
            &fork,
            ControlChange::SetPermissions {
                credential: signer.public_key().credential_id(),
                permissions: vec![Permission::Edit, Permission::Import],
            },
            &mut root_signer,
        )
        .unwrap();
        fork.apply(change).unwrap();
        assert!(check_admission(&action, &signing_policy, &fork).is_err());
        let mut replacement_root = MemorySigner::from_seed([71; 32]);
        let mut replacement = PolicyState::new(TrustAnchor::new(
            signing_policy.project(),
            signing_policy.domain(),
            replacement_root.public_key(),
        ));
        let change = confirmed_control(
            &replacement,
            ControlChange::Enroll {
                subject: user(),
                public_key: signer.public_key(),
                permissions: vec![Permission::Edit],
            },
            &mut replacement_root,
        )
        .unwrap();
        replacement.apply(change).unwrap();
        assert!(check_admission(&action, &signing_policy, &replacement).is_err());
    }

    #[test]
    fn canonical_profile_one_known_answer() {
        let (policy, signer, _) = fixture(user(), vec![Permission::Edit]);
        let mut body = body(&policy, &signer, Operation::Edit(edit()));
        body.credential = CredentialId::from_bytes([13; 32]);
        body.policy = root(12);
        body.sources = vec![root(14), root(15)];
        let canonical = body.canonical_bytes().unwrap();
        assert_eq!(canonical.len(), 405);
        // Independently assembled fixed-width profile vector; changing the
        // profile requires an explicit compatibility decision and new vectors.
        assert_eq!(
            body.digest().unwrap().to_string(),
            "6809090e08e3ee5e16fc1f01e5134bf75bc637f9081a2cd913fcb7b241dd4e34"
        );
    }
    #[test]
    fn faulty_external_signer_cannot_report_a_successful_action() {
        struct FaultySigner(MemorySigner);
        impl Signer for FaultySigner {
            fn public_key(&self) -> super::super::crypto::PublicKey {
                self.0.public_key()
            }
            fn sign(&mut self, _: &[u8]) -> Result<Signature, CryptoError> {
                Ok(Signature::from_bytes([0; 64]))
            }
        }
        let (policy, signer, _) = fixture(user(), vec![Permission::Edit]);
        let body = body(&policy, &signer, Operation::Edit(edit()));
        let mut faulty = FaultySigner(signer);
        assert!(matches!(
            sign_action(body, &mut faulty, SigningIntent::Routine),
            Err(ActionError::Crypto(CryptoError::InvalidSignature))
        ));
    }
    #[test]
    fn signed_proof_activation_blocks_new_legacy_realization_without_erasing_evidence() {
        let (mut policy, mut signer, mut authority) = fixture(user(), vec![Permission::Edit]);
        let historical = policy.clone();
        let action = sign_action(
            body(&policy, &signer, Operation::Edit(edit())),
            &mut signer,
            SigningIntent::Routine,
        )
        .unwrap();
        verify_action(&action, &historical).unwrap();
        require_realization_device(&action, &historical).unwrap();
        let marker = confirmed_control(
            &policy,
            ControlChange::RequireCredentialProofs,
            &mut authority,
        )
        .unwrap();
        policy.apply(marker).unwrap();
        verify_action(&action, &historical).unwrap();
        // Historical eligibility alone does not grant a post-marker realization.
        check_admission(&action, &historical, &policy).unwrap();
        assert!(require_realization_device(&action, &policy).is_err());
        let later = sign_action(
            body(&policy, &signer, Operation::Edit(edit())),
            &mut signer,
            SigningIntent::Routine,
        )
        .unwrap();
        verify_action(&later, &policy).unwrap();
        assert!(require_realization_device(&later, &policy).is_err());
    }
    #[test]
    fn realization_device_guard_accepts_exact_lifecycle_binding_and_rejects_another_node() {
        use crate::identity::enrollment::{
            EnrollmentCeremony, EnrollmentChallenge, EnrollmentPurpose, SignedEnrollmentChallenge,
        };
        let (mut policy, mut old, mut authority) = fixture(user(), vec![Permission::Edit]);
        let marker = confirmed_control(
            &policy,
            ControlChange::RequireCredentialProofs,
            &mut authority,
        )
        .unwrap();
        policy.apply(marker).unwrap();
        let mut new = MemorySigner::from_seed([5; 32]);
        let request = EnrollmentChallenge {
            profile: 1,
            project: policy.project(),
            domain: policy.domain(),
            anchor: policy.anchor_head(),
            policy: policy.head(),
            id: crate::EnrollmentId::from_bytes([9; 16]),
            subject: user(),
            public_key: new.public_key(),
            device: NodeId::from_bytes([10; 16]),
            permissions: vec![Permission::Edit],
            purpose: EnrollmentPurpose::Rotation {
                previous: old.public_key().credential_id(),
            },
            issuer: authority.public_key().credential_id(),
        };
        let digest = request.digest().unwrap();
        let challenge = SignedEnrollmentChallenge::sign(request, &mut authority, digest).unwrap();
        let ceremony = EnrollmentCeremony::sign(challenge, &mut new, Some(&mut old)).unwrap();
        let control = confirmed_control(
            &policy,
            ControlChange::CredentialLifecycle {
                ceremony: Box::new(ceremony),
            },
            &mut authority,
        )
        .unwrap();
        policy.apply(control).unwrap();
        let action = sign_action(
            body(&policy, &new, Operation::Edit(edit())),
            &mut new,
            SigningIntent::Routine,
        )
        .unwrap();
        verify_action(&action, &policy).unwrap();
        require_realization_device(&action, &policy).unwrap();
        let mut wrong = action.body;
        wrong.node = NodeId::from_bytes([11; 16]);
        let wrong = sign_action(wrong, &mut new, SigningIntent::Routine).unwrap();
        assert!(verify_action(&wrong, &policy).is_err());
        assert!(require_realization_device(&wrong, &policy).is_err());
    }
}
