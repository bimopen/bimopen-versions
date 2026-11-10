// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Protected software credentials and public, content-confirmed ceremonies.
//!
//! Public files never contain seed material. No command implicitly enrolls a
//! local handle; signing, enrollment retention and shared admission are distinct.
//! All invalid public contexts are rejected before initializing/unlocking a
//! native provider. Actual OS-vault mutation needs host/user authorization.
use super::AuthorityArgs;
use clap::{Args, Subcommand};
use gitb_core::{
    ContentId, EnrollmentId, NodeId, ProjectId, Repository,
    identity::{
        action::{ActionBody, SigningIntent, check_admission, sign_action},
        crypto::PublicKey,
        enrollment::{
            ENROLLMENT_PROFILE, EnrollmentChallenge, EnrollmentProof, EnrollmentPurpose,
            SignedEnrollmentChallenge,
        },
        policy::{
            ControlChange, ControlRecord, Permission, PolicyState, SignedControlRecord, Subject,
        },
    },
};
use gitb_credentials::{
    CredentialManager, CredentialOwner, CredentialScope, Entropy, PendingCredential, SecretStore,
    SystemEntropy, native::NativeStore,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_PUBLIC_BYTES: u64 = 128 * 1024;

#[derive(Subcommand)]
pub enum CredentialCommand {
    /// Initialize the selected store connection without accessing secret entries.
    Probe,
    /// Create a pending native-store key; persist its public handle before OS write.
    Create {
        #[arg(long)]
        scope: PathBuf,
        #[arg(long)]
        handle: PathBuf,
    },
    /// Inspect only a bounded public local handle; never accesses a native store.
    Inspect { handle: PathBuf },
    /// Inspect an unsigned action and the exact digest required by sign-action.
    InspectAction { body: PathBuf },
    /// Inspect an unsigned control and the exact digest required by sign-control.
    InspectControl { record: PathBuf },
    /// Inspect an unsigned or signed enrollment challenge without store access.
    InspectChallenge {
        challenge: PathBuf,
        #[arg(long)]
        signed: bool,
    },
    /// Inspect a public new-key proof and the exact existing-key endorsement digest.
    InspectProof { proof: PathBuf },
    /// Sign exact action intent; authority-root handles cannot sign model actions.
    SignAction {
        path: PathBuf,
        #[command(flatten)]
        policy: PolicyArgs,
        #[command(flatten)]
        key: HandleArgs,
        #[arg(long)]
        body: PathBuf,
        #[arg(long)]
        confirm: ContentId,
        #[arg(long)]
        output: PathBuf,
    },
    /// Prepare a control for explicit review; no private key or native store needed.
    PrepareControl {
        path: PathBuf,
        #[command(flatten)]
        policy: PolicyArgs,
        #[command(flatten)]
        key: HandleArgs,
        #[arg(long)]
        change: PathBuf,
        #[arg(long)]
        new_authority: bool,
        #[arg(long)]
        output: PathBuf,
    },
    /// Sign an exact reviewed control without appending it to project history.
    SignControl {
        path: PathBuf,
        #[command(flatten)]
        policy: PolicyArgs,
        #[command(flatten)]
        key: HandleArgs,
        #[arg(long)]
        record: PathBuf,
        #[arg(long)]
        new_authority: bool,
        #[arg(long)]
        confirm: ContentId,
        #[arg(long)]
        output: PathBuf,
    },
    /// Prepare a fresh authority challenge from a bounded public enrollment intent.
    PrepareChallenge {
        path: PathBuf,
        #[command(flatten)]
        policy: PolicyArgs,
        #[command(flatten)]
        key: HandleArgs,
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Authority-sign the exact reviewed public challenge.
    SignChallenge {
        path: PathBuf,
        #[command(flatten)]
        policy: PolicyArgs,
        #[command(flatten)]
        key: HandleArgs,
        #[arg(long)]
        challenge: PathBuf,
        #[arg(long)]
        confirm: ContentId,
        #[arg(long)]
        output: PathBuf,
    },
    /// On the new device, prove possession of its exact requested key.
    ProveEnrollment {
        path: PathBuf,
        #[command(flatten)]
        policy: PolicyArgs,
        #[command(flatten)]
        key: HandleArgs,
        #[arg(long)]
        challenge: PathBuf,
        #[arg(long)]
        confirm: ContentId,
        #[arg(long)]
        output: PathBuf,
    },
    /// On the existing device, endorse a verified new-device public proof.
    EndorseEnrollment {
        path: PathBuf,
        #[command(flatten)]
        policy: PolicyArgs,
        #[command(flatten)]
        key: HandleArgs,
        #[arg(long)]
        proof: PathBuf,
        #[arg(long)]
        confirm: ContentId,
        #[arg(long)]
        output: PathBuf,
    },
    /// Complete public first-enrollment/recovery evidence without an old private key.
    CompleteEnrollment {
        path: PathBuf,
        #[command(flatten)]
        policy: PolicyArgs,
        #[arg(long)]
        proof: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
}
#[derive(Args)]
pub struct HandleArgs {
    #[arg(long)]
    handle: PathBuf,
    /// Independently expected local logical node, not hardware attestation.
    #[arg(long)]
    node: NodeId,
}
#[derive(Args)]
pub struct PolicyArgs {
    #[command(flatten)]
    authority: AuthorityArgs,
    #[arg(long)]
    remembered_policy: Option<ContentId>,
    #[arg(long)]
    expected_policy: ContentId,
}
struct LoadedPolicy<'a> {
    state: PolicyState,
    args: &'a PolicyArgs,
    store: gitb_trust::TrustStore,
    path: PathBuf,
    new_authority: bool,
}
impl std::ops::Deref for LoadedPolicy<'_> {
    type Target = PolicyState;
    fn deref(&self) -> &PolicyState {
        &self.state
    }
}
impl LoadedPolicy<'_> {
    fn verify_current(&self, guard: &gitb_trust::StoreGuard) -> Result<()> {
        super::trust::check_root(&self.args.authority, guard)?;
        let pin = guard.pin(self.args.authority.project, self.args.authority.domain)?;
        let mut floors = vec![pin.checkpoint().head];
        if let Some(extra) = self.args.remembered_policy {
            floors.push(extra);
        }
        let repository = Repository::open(&self.path)?;
        let anchor = self.args.authority.anchor(&repository)?;
        let current = if self.new_authority {
            repository.prepare_lifecycle_authority(&anchor)?
        } else {
            repository.authority_policy_snapshot_with_checkpoints(&anchor, &floors)?
        };
        super::trust::observe_policy(
            guard,
            &self.args.authority,
            &current,
            self.args.remembered_policy,
        )?;
        if current.head() != self.state.head() {
            return Err(
                "presented policy changed after signing preparation; no artifact exported".into(),
            );
        }
        Ok(())
    }
    fn recheck(&self) -> Result<()> {
        let guard = self.store.guard()?;
        self.verify_current(&guard)
    }
    fn publish(&self, output: PublicOutput, value: &impl Serialize) -> Result<()> {
        let guard = self.store.guard()?;
        self.verify_current(&guard)?;
        // No provider call occurs while account-store ownership is held. Keep
        // this short final guard through durable no-overwrite artifact export.
        output.publish(value)
    }
}
impl PolicyArgs {
    fn load(&self, path: &Path, new_authority: bool) -> Result<LoadedPolicy<'_>> {
        let store = super::trust::independent_store(&self.authority.trust_store, path)?;
        let repository = Repository::open(path)?;
        let anchor = self.authority.anchor(&repository)?;
        let guard = store.guard()?;
        super::trust::check_root(&self.authority, &guard)?;
        let floor = guard
            .pin(self.authority.project, self.authority.domain)?
            .checkpoint()
            .head;
        let mut checkpoints = vec![floor];
        if let Some(extra) = self.remembered_policy {
            checkpoints.push(extra);
        }
        let policy = if new_authority {
            if checkpoints.iter().any(|known| *known != anchor.head()) {
                return Err(
                    "new authority does not match the independently remembered initial checkpoint"
                        .into(),
                );
            }
            repository.prepare_lifecycle_authority(&anchor)?
        } else {
            repository.authority_policy_snapshot_with_checkpoints(&anchor, &checkpoints)?
        };
        super::trust::observe_policy(&guard, &self.authority, &policy, self.remembered_policy)?;
        if policy.head() != self.expected_policy {
            return Err(
                "presented policy does not match the independently expected checkpoint".into(),
            );
        }
        drop(guard);
        Ok(LoadedPolicy {
            state: policy,
            args: self,
            store,
            path: path.to_path_buf(),
            new_authority,
        })
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicHandle {
    profile: u16,
    pending: PendingCredential,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnrollmentIntent {
    subject: Subject,
    public_key: PublicKey,
    device: NodeId,
    permissions: Vec<Permission>,
    purpose: EnrollmentPurpose,
}
fn read_bytes(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_PUBLIC_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PUBLIC_BYTES {
        return Err("public credential input exceeds its byte limit".into());
    }
    Ok(bytes)
}
fn read_public<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&read_bytes(path)?).map_err(|_| "invalid public credential input".into())
}
fn read_handle(path: &Path) -> Result<PendingCredential> {
    let handle: PublicHandle = read_public(path)?;
    if handle.profile != 1 {
        return Err("unsupported public credential handle profile".into());
    }
    handle.pending.validate()?;
    Ok(handle.pending)
}
pub(crate) struct PublicOutput {
    path: PathBuf,
    temporary: tempfile::NamedTempFile,
}
impl PublicOutput {
    pub(crate) fn new(path: PathBuf) -> Result<Self> {
        match std::fs::symlink_metadata(&path) {
            Ok(_) => return Err("public output already exists; no overwrite performed".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let temporary = tempfile::Builder::new()
            .prefix(".gitb-public-")
            .tempfile_in(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temporary
                .as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(Self { path, temporary })
    }
    fn publish<T: Serialize>(self, value: &T) -> Result<()> {
        self.publish_bounded(value, MAX_PUBLIC_BYTES)
    }

    pub(crate) fn publish_bounded<T: Serialize>(mut self, value: &T, max_bytes: u64) -> Result<()> {
        let bytes = serde_json::to_vec(value)?;
        if bytes.len() as u64 > max_bytes {
            return Err("public output exceeds its byte limit".into());
        }
        self.temporary.write_all(&bytes)?;
        self.temporary.flush()?;
        self.temporary.as_file().sync_all()?;
        let file = self
            .temporary
            .persist_noclobber(&self.path)
            .map_err(|_| "public output could not be published without overwrite")?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            let parent = self
                .path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            File::open(parent)?.sync_all()?;
        }
        Ok(())
    }
}
fn check_handle(
    handle: &PendingCredential,
    project: ProjectId,
    node: NodeId,
    owner: CredentialOwner,
    key: PublicKey,
) -> Result<()> {
    handle.validate()?;
    if handle.scope()
        != (CredentialScope {
            project,
            owner,
            node,
        })
        || handle.public_key() != key
    {
        return Err(
            "local handle does not match the explicitly expected project, owner, node and key"
                .into(),
        );
    }
    Ok(())
}
fn check_issuer(
    handle: &PendingCredential,
    node: NodeId,
    policy: &PolicyState,
    issuer: gitb_core::CredentialId,
) -> Result<()> {
    let key = policy.control_issuer_key(issuer)?;
    let owner = if issuer == policy.root_credential() {
        CredentialOwner::AuthorityRoot
    } else {
        CredentialOwner::Subject(
            policy
                .binding(issuer)
                .ok_or("control issuer is unavailable")?
                .subject,
        )
    };
    check_handle(handle, policy.project(), node, owner, key)?;
    if policy
        .binding(issuer)
        .and_then(|binding| binding.device)
        .is_some_and(|device| device != node)
    {
        return Err("control issuer device differs from the expected local node".into());
    }
    Ok(())
}
fn check_confirmation(actual: ContentId, expected: ContentId) -> Result<()> {
    if actual != expected {
        return Err("explicit confirmation does not match the exact public content".into());
    }
    Ok(())
}
fn validate_action(
    body: &ActionBody,
    handle: &PendingCredential,
    node: NodeId,
    policy: &PolicyState,
    confirmation: ContentId,
) -> Result<()> {
    body.validate()?;
    check_confirmation(body.digest()?, confirmation)?;
    if body.project != policy.project()
        || body.domain != policy.domain()
        || body.policy != policy.head()
        || body.node != node
    {
        return Err("action does not match the exact expected policy and local node".into());
    }
    let authorization =
        policy.authorize(body.credential, body.actor, body.operation.permission())?;
    check_handle(
        handle,
        body.project,
        node,
        CredentialOwner::Subject(body.actor),
        authorization.public_key,
    )?;
    if handle.credential_id() != body.credential
        || policy
            .binding(body.credential)
            .and_then(|binding| binding.device)
            .is_some_and(|device| device != node)
    {
        return Err("action credential device binding does not match the local handle".into());
    }
    if matches!(
        body.operation,
        gitb_core::identity::action::Operation::Edit(_)
    ) && policy.credential_proofs_required()
        && policy
            .binding(body.credential)
            .and_then(|binding| binding.device)
            != Some(node)
    {
        return Err("edit signing requires the credential's exact attested device after proof-mode activation".into());
    }
    Ok(())
}
fn with_manager<B: SecretStore, E: Entropy, T>(
    manager: &CredentialManager<B, E>,
    handle: &PendingCredential,
    operation: impl FnOnce(&mut gitb_credentials::UnlockedCredential) -> Result<T>,
) -> Result<T> {
    let ticket = manager.prepare_unlock(handle)?;
    let mut signer = manager.unlock_prepared(ticket)?;
    let result = operation(&mut signer);
    manager.lock()?;
    result
}
fn with_native<T>(
    handle: &PendingCredential,
    operation: impl FnOnce(&mut gitb_credentials::UnlockedCredential) -> Result<T>,
) -> Result<T> {
    let manager = CredentialManager::new(NativeStore::new()?, SystemEntropy);
    with_manager(&manager, handle, operation)
}
fn validate_control(
    record: &ControlRecord,
    handle: &PendingCredential,
    node: NodeId,
    policy: &PolicyState,
    confirmation: ContentId,
    new_authority: bool,
) -> Result<()> {
    check_confirmation(record.digest()?, confirmation)?;
    policy.validate_prepared_control(record)?;
    if new_authority && !matches!(record.change, ControlChange::RequireCredentialProofs) {
        return Err("new authority bootstrap only signs proof-mode activation".into());
    }
    check_issuer(handle, node, policy, record.issuer)
}
fn validate_new_key(
    challenge: &SignedEnrollmentChallenge,
    handle: &PendingCredential,
    node: NodeId,
    policy: &PolicyState,
    confirmation: ContentId,
) -> Result<()> {
    challenge.verify_at(policy)?;
    check_confirmation(challenge.body.digest()?, confirmation)?;
    check_handle(
        handle,
        challenge.body.project,
        node,
        CredentialOwner::Subject(challenge.body.subject),
        challenge.body.public_key,
    )?;
    if challenge.body.device != node {
        return Err("enrollment challenge targets a different logical device".into());
    }
    Ok(())
}
fn validate_endorser(
    proof: &EnrollmentProof,
    handle: &PendingCredential,
    node: NodeId,
    policy: &PolicyState,
    confirmation: ContentId,
) -> Result<()> {
    proof.verify_at(policy)?;
    if !proof.challenge.body.purpose.requires_endorsement() {
        return Err("this enrollment purpose does not require an existing-key endorsement".into());
    }
    check_confirmation(
        ContentId::hash(&proof.challenge.endorsement_signing_bytes(&proof.proof)?),
        confirmation,
    )?;
    let existing = proof
        .challenge
        .body
        .purpose
        .existing_credential()
        .ok_or("existing endorsement credential is unavailable")?;
    let binding = policy
        .binding(existing)
        .ok_or("existing endorsement credential is unavailable")?;
    check_handle(
        handle,
        policy.project(),
        node,
        CredentialOwner::Subject(binding.subject),
        binding.public_key,
    )?;
    if handle.credential_id() != existing || binding.device.is_some_and(|device| device != node) {
        return Err("endorsement must run on the explicitly bound existing device".into());
    }
    Ok(())
}
fn check_reservation(
    path: &Path,
    expected: gitb_core::ProjectCredential,
    required: bool,
) -> Result<()> {
    let repository = Repository::open(path)?;
    match repository.find_project_credential(expected.credential())? {
        Some(actual) if actual != expected => {
            return Err(
                "public context conflicts with the permanent project credential reservation".into(),
            );
        }
        None if required => {
            return Err("known credential lacks its permanent project reservation".into());
        }
        _ => {}
    }
    Ok(())
}
fn check_handle_reservation(
    path: &Path,
    handle: &PendingCredential,
    policy: &PolicyState,
) -> Result<()> {
    let binding = match handle.scope().owner {
        CredentialOwner::AuthorityRoot => gitb_core::ProjectCredentialBinding::AuthorityRoot,
        CredentialOwner::Subject(subject) => gitb_core::ProjectCredentialBinding::Subject {
            subject,
            device: policy
                .binding(handle.credential_id())
                .map(|binding| binding.device)
                .unwrap_or(Some(handle.scope().node)),
        },
    };
    check_reservation(
        path,
        gitb_core::ProjectCredential {
            public_key: handle.public_key(),
            binding,
        },
        policy.credential_proofs_required(),
    )
}
fn check_existing_reservation(
    path: &Path,
    policy: &PolicyState,
    credential: gitb_core::CredentialId,
) -> Result<()> {
    let binding = policy
        .binding(credential)
        .ok_or("referenced credential is unavailable")?;
    check_reservation(
        path,
        gitb_core::ProjectCredential {
            public_key: binding.public_key,
            binding: gitb_core::ProjectCredentialBinding::Subject {
                subject: binding.subject,
                device: binding.device,
            },
        },
        policy.credential_proofs_required(),
    )
}
fn check_issuer_reservation(
    path: &Path,
    policy: &PolicyState,
    issuer: gitb_core::CredentialId,
) -> Result<()> {
    let public_key = policy.control_issuer_key(issuer)?;
    if issuer == policy.root_credential() {
        check_reservation(
            path,
            gitb_core::ProjectCredential {
                public_key,
                binding: gitb_core::ProjectCredentialBinding::AuthorityRoot,
            },
            policy.credential_proofs_required(),
        )
    } else {
        check_existing_reservation(path, policy, issuer)
    }
}
fn check_challenge_reservation(
    path: &Path,
    body: &EnrollmentChallenge,
    policy: &PolicyState,
) -> Result<()> {
    check_issuer_reservation(path, policy, body.issuer)?;
    check_reservation(
        path,
        gitb_core::ProjectCredential {
            public_key: body.public_key,
            binding: gitb_core::ProjectCredentialBinding::Subject {
                subject: body.subject,
                device: Some(body.device),
            },
        },
        false,
    )?;
    if let Some(existing) = body.purpose.existing_credential() {
        check_existing_reservation(path, policy, existing)?;
    }
    Ok(())
}
fn check_control_reservations(
    path: &Path,
    record: &ControlRecord,
    handle: &PendingCredential,
    policy: &PolicyState,
) -> Result<()> {
    check_handle_reservation(path, handle, policy)?;
    let previous = match &record.change {
        ControlChange::Enroll {
            subject,
            public_key,
            ..
        } => {
            return check_reservation(
                path,
                gitb_core::ProjectCredential {
                    public_key: *public_key,
                    binding: gitb_core::ProjectCredentialBinding::Subject {
                        subject: *subject,
                        device: None,
                    },
                },
                false,
            );
        }
        ControlChange::CredentialLifecycle { ceremony } => {
            check_challenge_reservation(path, &ceremony.challenge.body, policy)?;
            ceremony.challenge.body.purpose.existing_credential()
        }
        ControlChange::Revoke { credential } | ControlChange::SetPermissions { credential, .. } => {
            Some(*credential)
        }
        ControlChange::RequireCredentialProofs => None,
    };
    if let Some(credential) = previous {
        check_existing_reservation(path, policy, credential)?;
    }
    Ok(())
}
fn persist_new_handle<B: SecretStore, E: Entropy>(
    manager: &CredentialManager<B, E>,
    scope: CredentialScope,
    target: PublicOutput,
) -> Result<PendingCredential> {
    let prepared = manager.prepare_creation(scope)?;
    let pending = prepared.metadata().clone();
    target.publish(&PublicHandle {
        profile: 1,
        pending: pending.clone(),
    })?;
    let result = manager.persist_pending(&prepared);
    drop(prepared);
    if result.is_err() {
        return Err("native credential persistence failed; public pending handle retained for explicit recovery".into());
    }
    Ok(pending)
}
fn artifact_result(kind: &str, digest: ContentId) -> Value {
    json!({"artifact":kind,"content":digest,"retained":false,"authority_enrollment_completed":false,"shared_admission":false})
}

pub fn run(command: CredentialCommand) -> Result<Value> {
    Ok(match command {
        CredentialCommand::Probe => match NativeStore::new() {
            Ok(store) => {
                json!({"available":true,"capabilities":store.capabilities(),"secret_entry_accessed":false,"runtime_qualified":false})
            }
            Err(_) => {
                json!({"available":false,"secret_entry_accessed":false,"fallback_selected":false,"runtime_qualified":false})
            }
        },
        CredentialCommand::Create { scope, handle } => {
            let scope: CredentialScope = read_public(&scope)?;
            if let CredentialOwner::Subject(Subject::Node(node)) = scope.owner
                && node != scope.node
            {
                return Err("node credential owner must match its local logical node".into());
            }
            let target = PublicOutput::new(handle)?;
            let manager = CredentialManager::new(NativeStore::new()?, SystemEntropy);
            let pending = persist_new_handle(&manager, scope, target)?;
            json!({"pending":pending,"authority_enrollment_completed":false,"software_signing":true,"nonextractable_hardware":false})
        }
        CredentialCommand::Inspect { handle } => {
            let handle = read_handle(&handle)?;
            json!({"pending":handle,"secret_entry_accessed":false,"authority_enrollment_verified":false})
        }
        CredentialCommand::InspectAction { body } => {
            let body: ActionBody = read_public(&body)?;
            json!({"body":body,"confirmation":body.digest()?,"signature_created":false})
        }
        CredentialCommand::InspectControl { record } => {
            let record: ControlRecord = read_public(&record)?;
            json!({"record":record,"confirmation":record.digest()?,"signature_created":false})
        }
        CredentialCommand::InspectChallenge { challenge, signed } => {
            if signed {
                let challenge: SignedEnrollmentChallenge = read_public(&challenge)?;
                json!({"challenge":challenge,"confirmation":challenge.body.digest()?,"authority_verified":false})
            } else {
                let body: EnrollmentChallenge = read_public(&challenge)?;
                json!({"body":body,"confirmation":body.digest()?,"signature_created":false})
            }
        }
        CredentialCommand::InspectProof { proof } => {
            let proof = EnrollmentProof::decode(&read_bytes(&proof)?)?;
            json!({"proof":proof,"content":proof.id()?,"endorsement_confirmation":ContentId::hash(&proof.challenge.endorsement_signing_bytes(&proof.proof)?),"authority_verified":false})
        }
        CredentialCommand::SignAction {
            path,
            policy,
            key,
            body,
            confirm,
            output,
        } => {
            let policy = policy.load(&path, false)?;
            let handle = read_handle(&key.handle)?;
            let body: ActionBody = read_public(&body)?;
            validate_action(&body, &handle, key.node, &policy, confirm)?;
            check_handle_reservation(&path, &handle, &policy)?;
            let target = PublicOutput::new(output)?;
            policy.recheck()?;
            let signed = with_native(&handle, |signer| {
                Ok(sign_action(
                    body,
                    signer,
                    SigningIntent::ExplicitConfirmation {
                        body_digest: confirm,
                    },
                )?)
            })?;
            check_admission(&signed, &policy, &policy)?;
            let id = signed.content_id()?;
            policy.publish(target, &signed)?;
            artifact_result("signed-action", id)
        }
        CredentialCommand::PrepareControl {
            path,
            policy,
            key,
            change,
            new_authority,
            output,
        } => {
            let policy = policy.load(&path, new_authority)?;
            let handle = read_handle(&key.handle)?;
            let change: ControlChange = read_public(&change)?;
            let record = policy.prepare_control(change, handle.credential_id());
            let digest = record.digest()?;
            validate_control(&record, &handle, key.node, &policy, digest, new_authority)?;
            check_control_reservations(&path, &record, &handle, &policy)?;
            policy.publish(PublicOutput::new(output)?, &record)?;
            json!({"confirmation":digest,"signature_created":false})
        }
        CredentialCommand::SignControl {
            path,
            policy,
            key,
            record,
            new_authority,
            confirm,
            output,
        } => {
            let policy = policy.load(&path, new_authority)?;
            let handle = read_handle(&key.handle)?;
            let record: ControlRecord = read_public(&record)?;
            validate_control(&record, &handle, key.node, &policy, confirm, new_authority)?;
            check_control_reservations(&path, &record, &handle, &policy)?;
            let target = PublicOutput::new(output)?;
            policy.recheck()?;
            let signed = with_native(&handle, |signer| {
                Ok(SignedControlRecord::sign_record(record, signer, confirm)?)
            })?;
            let mut checked = policy.clone();
            checked.apply(signed.clone())?;
            let id = signed.id()?;
            policy.publish(target, &signed)?;
            artifact_result("signed-control", id)
        }
        CredentialCommand::PrepareChallenge {
            path,
            policy,
            key,
            request,
            output,
        } => {
            let policy = policy.load(&path, false)?;
            let handle = read_handle(&key.handle)?;
            let request: EnrollmentIntent = read_public(&request)?;
            check_issuer(&handle, key.node, &policy, handle.credential_id())?;
            check_handle_reservation(&path, &handle, &policy)?;
            let mut nonce = [0; 16];
            SystemEntropy.fill(&mut nonce)?;
            let body = EnrollmentChallenge {
                profile: ENROLLMENT_PROFILE,
                project: policy.project(),
                domain: policy.domain(),
                anchor: policy.anchor_head(),
                policy: policy.head(),
                id: EnrollmentId::from_bytes(nonce),
                subject: request.subject,
                public_key: request.public_key,
                device: request.device,
                permissions: request.permissions,
                purpose: request.purpose,
                issuer: handle.credential_id(),
            };
            body.validate_at(&policy)?;
            check_challenge_reservation(&path, &body, &policy)?;
            let digest = body.digest()?;
            policy.publish(PublicOutput::new(output)?, &body)?;
            json!({"confirmation":digest,"signature_created":false})
        }
        CredentialCommand::SignChallenge {
            path,
            policy,
            key,
            challenge,
            confirm,
            output,
        } => {
            let policy = policy.load(&path, false)?;
            let handle = read_handle(&key.handle)?;
            let body: EnrollmentChallenge = read_public(&challenge)?;
            body.validate_at(&policy)?;
            check_confirmation(body.digest()?, confirm)?;
            check_issuer(&handle, key.node, &policy, body.issuer)?;
            check_handle_reservation(&path, &handle, &policy)?;
            check_challenge_reservation(&path, &body, &policy)?;
            let target = PublicOutput::new(output)?;
            policy.recheck()?;
            let signed = with_native(&handle, |signer| {
                Ok(SignedEnrollmentChallenge::sign(body, signer, confirm)?)
            })?;
            signed.verify_at(&policy)?;
            let id = signed.id()?;
            policy.publish(target, &signed)?;
            artifact_result("signed-enrollment-challenge", id)
        }
        CredentialCommand::ProveEnrollment {
            path,
            policy,
            key,
            challenge,
            confirm,
            output,
        } => {
            let policy = policy.load(&path, false)?;
            let handle = read_handle(&key.handle)?;
            let challenge: SignedEnrollmentChallenge = read_public(&challenge)?;
            validate_new_key(&challenge, &handle, key.node, &policy, confirm)?;
            check_challenge_reservation(&path, &challenge.body, &policy)?;
            let target = PublicOutput::new(output)?;
            policy.recheck()?;
            let proof = with_native(&handle, |signer| {
                Ok(EnrollmentProof::sign(challenge, signer)?)
            })?;
            proof.verify_at(&policy)?;
            let id = proof.id()?;
            policy.publish(target, &proof)?;
            artifact_result("new-key-public-proof", id)
        }
        CredentialCommand::EndorseEnrollment {
            path,
            policy,
            key,
            proof,
            confirm,
            output,
        } => {
            let policy = policy.load(&path, false)?;
            let handle = read_handle(&key.handle)?;
            let proof = EnrollmentProof::decode(&read_bytes(&proof)?)?;
            validate_endorser(&proof, &handle, key.node, &policy, confirm)?;
            check_handle_reservation(&path, &handle, &policy)?;
            check_challenge_reservation(&path, &proof.challenge.body, &policy)?;
            let target = PublicOutput::new(output)?;
            policy.recheck()?;
            let ceremony = with_native(&handle, |signer| Ok(proof.endorse(&policy, signer)?))?;
            ceremony.verify_at(&policy)?;
            let id = ceremony.id()?;
            policy.publish(target, &ceremony)?;
            artifact_result("complete-enrollment-ceremony", id)
        }
        CredentialCommand::CompleteEnrollment {
            path,
            policy,
            proof,
            output,
        } => {
            let policy = policy.load(&path, false)?;
            let proof = EnrollmentProof::decode(&read_bytes(&proof)?)?;
            check_challenge_reservation(&path, &proof.challenge.body, &policy)?;
            let ceremony = proof.into_ceremony(&policy)?;
            let id = ceremony.id()?;
            policy.publish(PublicOutput::new(output)?, &ceremony)?;
            artifact_result("complete-enrollment-ceremony", id)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitb_core::{
        ActionId, BranchId, DomainId, SessionId, UserId,
        identity::{
            action::{EditIntent, Operation},
            crypto::{MemorySigner, Signature, Signer},
        },
    };
    use gitb_credentials::{
        CreationGuarantee, CredentialError, LocalSlot, ProviderCapabilities, SecretProtection,
        StoredSecret,
    };
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
    };
    #[derive(Default)]
    struct Data {
        values: BTreeMap<LocalSlot, Vec<u8>>,
        reads: usize,
        writes: usize,
        fail_write: bool,
        required_locator: Option<PathBuf>,
    }
    struct Store(Arc<Mutex<Data>>);
    impl SecretStore for Store {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                protection: SecretProtection::InMemoryTestOnly,
                creation: CreationGuarantee::ExclusiveCreate,
                persistent: false,
                nonextractable_signing: false,
                per_use_human_presence: false,
            }
        }
        fn read(&mut self, slot: LocalSlot) -> gitb_credentials::Result<Option<StoredSecret>> {
            let mut data = self.0.lock().unwrap();
            data.reads += 1;
            data.values
                .get(&slot)
                .cloned()
                .map(StoredSecret::new)
                .transpose()
        }
        fn create(
            &mut self,
            slot: LocalSlot,
            value: &StoredSecret,
        ) -> gitb_credentials::Result<()> {
            let mut data = self.0.lock().unwrap();
            if let Some(path) = &data.required_locator {
                let handle = read_handle(path).unwrap();
                assert_eq!(handle.slot(), slot);
            }
            if data.values.contains_key(&slot) {
                return Err(CredentialError::Collision);
            }
            data.writes += 1;
            data.values.insert(slot, value.as_bytes().to_vec());
            if data.fail_write {
                Err(CredentialError::Storage)
            } else {
                Ok(())
            }
        }
        fn delete(&mut self, slot: LocalSlot) -> gitb_credentials::Result<()> {
            self.0.lock().unwrap().values.remove(&slot);
            Ok(())
        }
    }
    struct Random(u8);
    impl Entropy for Random {
        fn fill(&mut self, bytes: &mut [u8]) -> gitb_credentials::Result<()> {
            bytes.fill(self.0);
            self.0 += 1;
            Ok(())
        }
    }
    type Manager = CredentialManager<Store, Random>;
    fn scope(node: u8) -> CredentialScope {
        CredentialScope {
            project: ProjectId::from_bytes([4; 16]),
            owner: CredentialOwner::Subject(Subject::User(UserId::from_bytes([3; 16]))),
            node: NodeId::from_bytes([node; 16]),
        }
    }
    fn manager(seed: u8) -> (Manager, Arc<Mutex<Data>>) {
        let data = Arc::new(Mutex::new(Data::default()));
        (
            CredentialManager::new(Store(Arc::clone(&data)), Random(seed)),
            data,
        )
    }
    fn fixture() -> (
        Manager,
        Arc<Mutex<Data>>,
        PendingCredential,
        PolicyState,
        MemorySigner,
    ) {
        let (manager, data) = manager(2);
        let handle = manager.create_pending(scope(5)).unwrap();
        let root = MemorySigner::from_seed([1; 32]);
        let mut policy = PolicyState::new(gitb_core::identity::policy::TrustAnchor::new(
            scope(5).project,
            DomainId::from_bytes([6; 16]),
            root.public_key(),
        ));
        let mut root = root;
        let change = ControlChange::Enroll {
            subject: Subject::User(UserId::from_bytes([3; 16])),
            public_key: handle.public_key(),
            permissions: vec![
                Permission::Edit,
                Permission::Comment,
                Permission::Administer,
            ],
        };
        let record = policy.prepare_control(change, root.public_key().credential_id());
        let digest = record.digest().unwrap();
        policy
            .apply(SignedControlRecord::sign_record(record, &mut root, digest).unwrap())
            .unwrap();
        (manager, data, handle, policy, root)
    }
    fn action(policy: &PolicyState, handle: &PendingCredential) -> ActionBody {
        ActionBody {
            version: 1,
            profile: 1,
            project: policy.project(),
            domain: policy.domain(),
            id: ActionId::from_bytes([7; 16]),
            actor: Subject::User(UserId::from_bytes([3; 16])),
            credential: handle.credential_id(),
            node: handle.scope().node,
            session: SessionId::from_bytes([8; 16]),
            policy: policy.head(),
            claimed_timestamp: None,
            sources: vec![],
            operation: Operation::Comment {
                content_root: ContentId::hash(b"body"),
                anchor_root: ContentId::hash(b"anchor"),
            },
        }
    }

    #[test]
    fn fake_provider_signs_actions_and_controls_and_locks_after_each_operation() {
        let (manager, _, handle, policy, _) = fixture();
        let body = action(&policy, &handle);
        let digest = body.digest().unwrap();
        validate_action(&body, &handle, handle.scope().node, &policy, digest).unwrap();
        let signed = with_manager(&manager, &handle, |signer| {
            Ok(sign_action(
                body,
                signer,
                SigningIntent::ExplicitConfirmation {
                    body_digest: digest,
                },
            )?)
        })
        .unwrap();
        check_admission(&signed, &policy, &policy).unwrap();
        let record = policy.prepare_control(
            ControlChange::SetPermissions {
                credential: handle.credential_id(),
                permissions: vec![Permission::Comment],
            },
            handle.credential_id(),
        );
        let digest = record.digest().unwrap();
        validate_control(
            &record,
            &handle,
            handle.scope().node,
            &policy,
            digest,
            false,
        )
        .unwrap();
        let signed = with_manager(&manager, &handle, |signer| {
            Ok(SignedControlRecord::sign_record(record, signer, digest)?)
        })
        .unwrap();
        let mut next = policy;
        next.apply(signed).unwrap();
    }
    #[test]
    fn invalid_public_action_context_never_reads_the_provider() {
        let (manager, data, handle, policy, _) = fixture();
        let original = action(&policy, &handle);
        let reads = data.lock().unwrap().reads;
        for case in 0..6 {
            let mut body = original.clone();
            let mut expected = body.digest().unwrap();
            let mut local = handle.clone();
            match case {
                0 => body.project = ProjectId::from_bytes([0; 16]),
                1 => body.domain = DomainId::from_bytes([0; 16]),
                2 => body.node = NodeId::from_bytes([0; 16]),
                3 => body.policy = ContentId::hash(b"stale"),
                4 => expected = ContentId::hash(b"wrong confirmation"),
                _ => {
                    let mut changed = handle.scope();
                    changed.owner = CredentialOwner::AuthorityRoot;
                    local = PendingCredential::from_local_configuration(
                        handle.slot(),
                        changed,
                        handle.public_key(),
                    );
                }
            }
            let result = (|| {
                validate_action(&body, &local, handle.scope().node, &policy, expected)?;
                with_manager(&manager, &local, |signer| {
                    Ok(sign_action(
                        body,
                        signer,
                        SigningIntent::ExplicitConfirmation {
                            body_digest: expected,
                        },
                    )?)
                })
            })();
            assert!(result.is_err());
            assert_eq!(data.lock().unwrap().reads, reads);
        }
    }
    #[test]
    fn concurrent_policy_learning_during_fake_unlock_blocks_stale_export() {
        let directory = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let repository_path = directory.path().join("repository");
        let store_path = directory.path().join("account");
        let (manager, data, handle, policy, mut root) = fixture();
        let anchor = gitb_core::identity::policy::TrustAnchor::new(
            policy.project(),
            policy.domain(),
            root.public_key(),
        );
        let repository = Repository::create(&repository_path, policy.project()).unwrap();
        repository.enable_authority_journal().unwrap();
        repository.register_authority(anchor.clone()).unwrap();
        for record in policy.records() {
            repository
                .append_control(&anchor, record.record.previous, record.clone())
                .unwrap();
        }
        drop(repository);
        let store = gitb_trust::TrustStore::create_new(&store_path).unwrap();
        let enrollment = gitb_core::identity::trust::TrustEnrollment {
            profile: 1,
            project: policy.project(),
            domain: policy.domain(),
            root: root.public_key(),
        };
        store
            .bootstrap(
                &enrollment,
                enrollment.fingerprint(),
                enrollment.digest().unwrap(),
            )
            .unwrap();
        let args = PolicyArgs {
            authority: AuthorityArgs {
                trust_store: store_path,
                project: policy.project(),
                domain: policy.domain(),
                trusted_root: root.public_key(),
            },
            remembered_policy: None,
            expected_policy: policy.head(),
        };
        let loaded = args.load(&repository_path, false).unwrap();
        loaded.recheck().unwrap();
        let body = action(&policy, &handle);
        let digest = body.digest().unwrap();
        let before_unlock = data.lock().unwrap().reads;
        let signed = with_manager(&manager, &handle, |signer| {
            // Acquiring this guard proves no account-store lock survives into
            // the fake provider operation. Another host can learn a revocation.
            let guard = store.guard()?;
            let mut newer = policy.clone();
            let record = newer.prepare_control(
                ControlChange::Revoke {
                    credential: handle.credential_id(),
                },
                root.public_key().credential_id(),
            );
            let confirmation = record.digest()?;
            newer.apply(SignedControlRecord::sign_record(
                record,
                &mut root,
                confirmation,
            )?)?;
            let pin = guard.pin(policy.project(), policy.domain())?;
            guard.advance(&pin.advance_verified_policy(&newer)?)?;
            Ok(sign_action(
                body,
                signer,
                SigningIntent::ExplicitConfirmation {
                    body_digest: digest,
                },
            )?)
        })
        .unwrap();
        let reads = data.lock().unwrap().reads;
        assert_eq!(reads, before_unlock + 1);
        let output = directory.path().join("stale-action.json");
        assert!(
            loaded
                .publish(PublicOutput::new(output.clone()).unwrap(), &signed)
                .is_err()
        );
        assert!(!output.exists());
        assert!(loaded.recheck().is_err());
        assert_eq!(data.lock().unwrap().reads, reads);
    }
    #[test]
    fn strict_edit_device_preflight_rejects_legacy_unknown_device_without_unlock() {
        let (manager, data, handle, mut policy, mut root) = fixture();
        let record = policy.prepare_control(
            ControlChange::RequireCredentialProofs,
            root.public_key().credential_id(),
        );
        let digest = record.digest().unwrap();
        policy
            .apply(SignedControlRecord::sign_record(record, &mut root, digest).unwrap())
            .unwrap();
        let mut body = action(&policy, &handle);
        body.operation = Operation::Edit(EditIntent {
            branch: BranchId::from_bytes([9; 16]),
            observed_base: ContentId::hash(b"base"),
            read_set: ContentId::hash(b"reads"),
            change_set: ContentId::hash(b"changes"),
            resource_root: ContentId::hash(b"resources"),
        });
        let reads = data.lock().unwrap().reads;
        let result = (|| {
            validate_action(&body, &handle, handle.scope().node, &policy, body.digest()?)?;
            with_manager(&manager, &handle, |_| Ok(()))
        })();
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("exact attested device")
        );
        assert_eq!(data.lock().unwrap().reads, reads);
    }
    #[test]
    fn two_device_public_proof_transfer_never_requires_both_private_keys_on_one_host() {
        let (old, old_data, old_handle, policy, mut root) = fixture();
        let (new, _) = manager(9);
        let new_handle = new.create_pending(scope(10)).unwrap();
        let body = EnrollmentChallenge {
            profile: ENROLLMENT_PROFILE,
            project: policy.project(),
            domain: policy.domain(),
            anchor: policy.anchor_head(),
            policy: policy.head(),
            id: EnrollmentId::from_bytes([12; 16]),
            subject: Subject::User(UserId::from_bytes([3; 16])),
            public_key: new_handle.public_key(),
            device: new_handle.scope().node,
            permissions: vec![Permission::Comment],
            purpose: EnrollmentPurpose::AdditionalDevice {
                existing: old_handle.credential_id(),
            },
            issuer: root.public_key().credential_id(),
        };
        body.validate_at(&policy).unwrap();
        let digest = body.digest().unwrap();
        let challenge = SignedEnrollmentChallenge::sign(body, &mut root, digest).unwrap();
        validate_new_key(
            &challenge,
            &new_handle,
            new_handle.scope().node,
            &policy,
            digest,
        )
        .unwrap();
        let proof = with_manager(&new, &new_handle, |signer| {
            Ok(EnrollmentProof::sign(challenge, signer)?)
        })
        .unwrap();
        let public_transfer = serde_json::to_vec(&proof).unwrap();
        drop(new);
        let proof = EnrollmentProof::decode(&public_transfer).unwrap();
        let endorsement = ContentId::hash(
            &proof
                .challenge
                .endorsement_signing_bytes(&proof.proof)
                .unwrap(),
        );
        let mut tampered = proof.clone();
        tampered.challenge.signature = Signature::from_bytes([0; 64]);
        let reads = old_data.lock().unwrap().reads;
        assert!(
            validate_endorser(
                &tampered,
                &old_handle,
                old_handle.scope().node,
                &policy,
                endorsement
            )
            .is_err()
        );
        assert_eq!(old_data.lock().unwrap().reads, reads);
        validate_endorser(
            &proof,
            &old_handle,
            old_handle.scope().node,
            &policy,
            endorsement,
        )
        .unwrap();
        let ceremony = with_manager(&old, &old_handle, |signer| {
            Ok(proof.endorse(&policy, signer)?)
        })
        .unwrap();
        ceremony.verify_at(&policy).unwrap();
        let record = policy.prepare_control(
            ControlChange::CredentialLifecycle {
                ceremony: Box::new(ceremony),
            },
            root.public_key().credential_id(),
        );
        let digest = record.digest().unwrap();
        let signed = SignedControlRecord::sign_record(record, &mut root, digest).unwrap();
        let mut next = policy;
        next.apply(signed).unwrap();
        assert_eq!(
            next.binding(new_handle.credential_id()).unwrap().device,
            Some(new_handle.scope().node)
        );
    }
    #[test]
    fn handle_is_published_and_synced_before_fake_external_write_and_survives_uncertain_ack() {
        let directory = tempfile::tempdir().unwrap();
        let handle_path = directory.path().join("public-handle.json");
        let (manager, data) = manager(2);
        {
            let mut data = data.lock().unwrap();
            data.required_locator = Some(handle_path.clone());
            data.fail_write = true;
        }
        assert!(
            persist_new_handle(
                &manager,
                scope(5),
                PublicOutput::new(handle_path.clone()).unwrap()
            )
            .is_err()
        );
        let pending = read_handle(&handle_path).unwrap();
        assert_eq!(data.lock().unwrap().writes, 1);
        assert!(data.lock().unwrap().values.contains_key(&pending.slot()));
        let content = std::fs::read_to_string(&handle_path).unwrap();
        assert!(!content.contains("seed"));
        assert!(!content.contains(&"02".repeat(32)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&handle_path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }
    #[test]
    fn public_exports_refuse_racing_overwrite_and_bound_inputs_and_outputs() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("public.json");
        let output = PublicOutput::new(path.clone()).unwrap();
        std::fs::write(&path, b"existing").unwrap();
        assert!(output.publish(&json!({"new":true})).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"existing");
        let large = directory.path().join("large.json");
        std::fs::write(&large, vec![b'x'; MAX_PUBLIC_BYTES as usize + 1]).unwrap();
        assert!(read_public::<PublicHandle>(&large).is_err());
        let destination = directory.path().join("never-published.json");
        assert!(
            PublicOutput::new(destination.clone())
                .unwrap()
                .publish(&"x".repeat(MAX_PUBLIC_BYTES as usize + 1))
                .is_err()
        );
        assert!(!destination.exists());
    }
}
