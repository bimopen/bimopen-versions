// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local sealed software Ed25519 credentials, separate from replicated content.
//!
//! Store access is synchronous and can prompt: hosts run prepared operations on
//! an appropriate worker. Tickets support asynchronous orchestration without
//! claiming that cancellation interrupts an operating-system authentication UI.
//! No backend falls back to plaintext files or a different protection profile.

use gitb_core::identity::{
    crypto::{CryptoError, MemorySigner, PublicKey, Signature, Signer},
    policy::Subject,
};
use gitb_core::{CredentialId, NodeId, ProjectId};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, Mutex, Weak},
};
use zeroize::{Zeroize, Zeroizing};

pub mod native;

const MAGIC: &[u8] = b"gitb-sealed-ed25519-v1\0";
const RECORD_LEN: usize = MAGIC.len() + 16 + 1 + 16 + 16 + 32 + 32 + 32;
/// Exact fixed-format records are smaller; this is an upper bound for backends.
pub const MAX_SECRET_RECORD_BYTES: usize = 512;
pub const MAX_PREPARED_OPERATIONS: usize = 64;
pub const MAX_UNLOCKED_SESSIONS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CredentialError {
    #[error("credential provider is unavailable")]
    Unavailable,
    #[error("credential entropy failed")]
    Entropy,
    #[error("credential entry was not found")]
    Missing,
    #[error("credential entry already exists")]
    Collision,
    #[error("credential lookup is ambiguous")]
    Ambiguous,
    #[error("credential storage access failed")]
    Storage,
    #[error("credential record is invalid")]
    InvalidRecord,
    #[error("credential record does not match the expected identity")]
    IdentityMismatch,
    #[error("credential operation was cancelled or invalidated")]
    Cancelled,
    #[error("credential operation capacity exceeded")]
    Capacity,
    #[error("credential session is locked")]
    Locked,
}
pub type Result<T> = std::result::Result<T, CredentialError>;

/// Local application scope, not proof of enrollment or human presence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum CredentialOwner {
    AuthorityRoot,
    Subject(Subject),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialScope {
    pub project: ProjectId,
    pub owner: CredentialOwner,
    pub node: NodeId,
}

/// A fixed-width opaque local locator. It never accepts service/path names.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LocalSlot([u8; 32]);
impl LocalSlot {
    /// Restore only from trusted local host configuration, never automatically
    /// from a repository, imported package, remote request or environment value.
    pub fn from_hex(value: &str) -> Result<Self> {
        if value.len() != 64
            || !value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(CredentialError::InvalidRecord);
        }
        let mut bytes = [0; 32];
        hex::decode_to_slice(value, &mut bytes).map_err(|_| CredentialError::InvalidRecord)?;
        Ok(Self(bytes))
    }
    pub fn to_hex(self) -> String {
        hex::encode(self.0)
    }
}
impl Serialize for LocalSlot {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}
impl<'de> Deserialize<'de> for LocalSlot {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = LocalSlot;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a 64-character lowercase hexadecimal local slot")
            }
            fn visit_str<E: serde::de::Error>(
                self,
                value: &str,
            ) -> std::result::Result<LocalSlot, E> {
                LocalSlot::from_hex(value).map_err(E::custom)
            }
        }
        deserializer.deserialize_str(Visitor)
    }
}
impl fmt::Debug for LocalSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalSlot([OPAQUE])")
    }
}

/// Public local handle. Creation does not enroll this credential in any policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingCredential {
    slot: LocalSlot,
    scope: CredentialScope,
    public_key: PublicKey,
    credential: CredentialId,
}
impl PendingCredential {
    /// Validate a public descriptor before any external provider access. This
    /// checks internal consistency, not authority enrollment or host trust.
    pub fn validate(&self) -> Result<()> {
        if self.public_key.credential_id() != self.credential {
            return Err(CredentialError::IdentityMismatch);
        }
        Ok(())
    }
    pub fn slot(&self) -> LocalSlot {
        self.slot
    }
    pub fn scope(&self) -> CredentialScope {
        self.scope
    }
    pub fn public_key(&self) -> PublicKey {
        self.public_key
    }
    pub fn credential_id(&self) -> CredentialId {
        self.credential
    }
    /// Reopen a locator from explicitly trusted local host configuration. This
    /// performs no storage access or write and does not attest enrollment.
    pub fn from_local_configuration(
        slot: LocalSlot,
        scope: CredentialScope,
        public_key: PublicKey,
    ) -> Self {
        Self {
            slot,
            scope,
            public_key,
            credential: public_key.credential_id(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum CreationGuarantee {
    /// The backend itself implements atomic create-if-absent.
    ExclusiveCreate,
    Unavailable,
    /// Random 256-bit names, collision check, process-local serialization and
    /// read-back verification. This is NOT cross-process exclusive creation.
    RandomSlotCheckedUpsert,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum SecretProtection {
    NativeStoreSealedSoftwareEd25519,
    InMemoryTestOnly,
    Unavailable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ProviderCapabilities {
    pub protection: SecretProtection,
    pub creation: CreationGuarantee,
    pub persistent: bool,
    pub nonextractable_signing: bool,
    pub per_use_human_presence: bool,
}

/// Secret ownership for backend implementations. No Debug/Display discloses it.
pub struct StoredSecret(Zeroizing<Vec<u8>>);
impl StoredSecret {
    pub fn new(mut value: Vec<u8>) -> Result<Self> {
        if value.len() > MAX_SECRET_RECORD_BYTES {
            value.zeroize();
            return Err(CredentialError::InvalidRecord);
        }
        Ok(Self(Zeroizing::new(value)))
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}
impl fmt::Debug for StoredSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StoredSecret([REDACTED])")
    }
}

/// Backends must not expose errors containing secret bytes. All calls for one
/// manager are serialized. Hosts should use one manager per account/backend.
pub trait SecretStore: Send {
    fn capabilities(&self) -> ProviderCapabilities;
    fn read(&mut self, slot: LocalSlot) -> Result<Option<StoredSecret>>;
    /// Called only for a newly random slot after a successful absence check.
    /// ExclusiveCreate backends must reject races. Checked-upsert backends must
    /// document the remaining same-account/concurrent-client boundary.
    fn create(&mut self, slot: LocalSlot, value: &StoredSecret) -> Result<()>;
    /// Explicit host deletion; never invoked to hide an uncertain create result.
    fn delete(&mut self, slot: LocalSlot) -> Result<()>;
}
pub trait Entropy: Send {
    fn fill(&mut self, bytes: &mut [u8]) -> Result<()>;
}
#[derive(Debug, Default)]
pub struct SystemEntropy;
impl Entropy for SystemEntropy {
    fn fill(&mut self, bytes: &mut [u8]) -> Result<()> {
        #[cfg(not(target_family = "wasm"))]
        {
            getrandom::fill(bytes).map_err(|_| CredentialError::Entropy)
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = bytes;
            Err(CredentialError::Unavailable)
        }
    }
}

/// An in-memory preparation containing a sealed-record preimage. Not serializable
/// or cloneable; dropping it wipes the owned record buffer. Its public metadata
/// is pending local state, never authority enrollment evidence.
pub struct PreparedCreation {
    metadata: PendingCredential,
    record: StoredSecret,
}
impl PreparedCreation {
    pub fn metadata(&self) -> &PendingCredential {
        &self.metadata
    }
}
impl fmt::Debug for PreparedCreation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PreparedCreation([REDACTED])")
    }
}

#[derive(Clone)]
pub struct UnlockTicket {
    owner: Weak<Mutex<SessionState>>,
    generation: u64,
    operation: u64,
    expected: PendingCredential,
}
impl fmt::Debug for UnlockTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UnlockTicket([OPAQUE])")
    }
}
struct SessionState {
    generation: u64,
    next_operation: u64,
    pending: BTreeMap<u64, PendingCredential>,
    unlocked: BTreeMap<u64, MemorySigner>,
}
impl SessionState {
    fn clear(&mut self) {
        self.pending.clear();
        self.unlocked.clear();
    }
}
fn lock_state(state: &Mutex<SessionState>) -> Result<std::sync::MutexGuard<'_, SessionState>> {
    match state.lock() {
        Ok(state) => Ok(state),
        Err(error) => {
            error.into_inner().clear();
            Err(CredentialError::Locked)
        }
    }
}
/// Prepared operations never hold a repository transaction. A cancelled or
/// locked operation cannot install a late key. Manager lock destroys all owned
/// unlocked signers; existing handles subsequently fail closed.
pub struct CredentialManager<B: SecretStore, E: Entropy = SystemEntropy> {
    backend: Mutex<B>,
    entropy: Mutex<E>,
    state: Arc<Mutex<SessionState>>,
}
impl<B: SecretStore, E: Entropy> fmt::Debug for CredentialManager<B, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CredentialManager([REDACTED])")
    }
}
impl<B: SecretStore, E: Entropy> CredentialManager<B, E> {
    pub fn new(backend: B, entropy: E) -> Self {
        Self {
            backend: Mutex::new(backend),
            entropy: Mutex::new(entropy),
            state: Arc::new(Mutex::new(SessionState {
                generation: 0,
                next_operation: 0,
                pending: BTreeMap::new(),
                unlocked: BTreeMap::new(),
            })),
        }
    }
    pub fn capabilities(&self) -> Result<ProviderCapabilities> {
        Ok(self
            .backend
            .lock()
            .map_err(|_| CredentialError::Storage)?
            .capabilities())
    }
    /// Persist a pending local key. No policy, enrollment event or project file
    /// is written. On uncertain persistence failure, leave the opaque slot for
    /// explicit recovery; never report an enrolled or usable identity.
    pub fn create_pending(&self, scope: CredentialScope) -> Result<PendingCredential> {
        let prepared = self.prepare_creation(scope)?;
        self.persist_pending(&prepared)
    }
    /// Generate only in memory. Hosts can durably retain the public metadata in
    /// their local account configuration before requesting an external write.
    /// No secret file or authority enrollment is created.
    pub fn prepare_creation(&self, scope: CredentialScope) -> Result<PreparedCreation> {
        let mut seed = Zeroizing::new([0; 32]);
        let mut slot = [0; 32];
        {
            let mut entropy = self.entropy.lock().map_err(|_| CredentialError::Entropy)?;
            entropy.fill(seed.as_mut())?;
            entropy.fill(&mut slot)?;
        }
        let signer = MemorySigner::from_seed_ref(&seed);
        let public_key = signer.public_key();
        let metadata = PendingCredential {
            slot: LocalSlot(slot),
            scope,
            public_key,
            credential: public_key.credential_id(),
        };
        let record = encode_record(&metadata, &seed)?;
        Ok(PreparedCreation { metadata, record })
    }
    /// A failure can mean the OS write happened but acknowledgement/read-back
    /// failed. Keep prepared.metadata() for explicit host recovery. This method
    /// never automatically deletes or overwrites an existing observed entry.
    pub fn persist_pending(&self, prepared: &PreparedCreation) -> Result<PendingCredential> {
        let metadata = &prepared.metadata;
        let mut backend = self.backend.lock().map_err(|_| CredentialError::Storage)?;
        if backend.read(metadata.slot)?.is_some() {
            return Err(CredentialError::Collision);
        }
        backend.create(metadata.slot, &prepared.record)?;
        let readback = backend
            .read(metadata.slot)?
            .ok_or(CredentialError::Missing)?;
        let _ = decode_record(metadata, &readback)?;
        Ok(metadata.clone())
    }
    pub fn prepare_unlock(&self, expected: &PendingCredential) -> Result<UnlockTicket> {
        expected.validate()?;
        let mut state = lock_state(&self.state)?;
        if state.pending.len() >= MAX_PREPARED_OPERATIONS {
            return Err(CredentialError::Capacity);
        }
        let operation = state.next_operation;
        state.next_operation = operation.checked_add(1).ok_or(CredentialError::Capacity)?;
        state.pending.insert(operation, expected.clone());
        Ok(UnlockTicket {
            owner: Arc::downgrade(&self.state),
            generation: state.generation,
            operation,
            expected: expected.clone(),
        })
    }
    pub fn cancel(&self, ticket: &UnlockTicket) -> Result<()> {
        if !Weak::ptr_eq(&ticket.owner, &Arc::downgrade(&self.state)) {
            return Err(CredentialError::Cancelled);
        }
        let mut state = lock_state(&self.state)?;
        if state.generation == ticket.generation {
            state.pending.remove(&ticket.operation);
        }
        Ok(())
    }
    /// May block or prompt. A host may move a ticket clone to a worker and keep
    /// the original for cancellation. Only one completion can consume it.
    pub fn unlock_prepared(&self, ticket: UnlockTicket) -> Result<UnlockedCredential> {
        if !Weak::ptr_eq(&ticket.owner, &Arc::downgrade(&self.state)) {
            return Err(CredentialError::Cancelled);
        }
        {
            let state = lock_state(&self.state)?;
            if state.generation != ticket.generation
                || state.pending.get(&ticket.operation) != Some(&ticket.expected)
            {
                return Err(CredentialError::Cancelled);
            }
        }
        let result = (|| {
            let mut backend = self.backend.lock().map_err(|_| CredentialError::Storage)?;
            let stored = backend
                .read(ticket.expected.slot)?
                .ok_or(CredentialError::Missing)?;
            decode_record(&ticket.expected, &stored)
        })();
        let mut state = lock_state(&self.state)?;
        if state.generation != ticket.generation
            || state.pending.remove(&ticket.operation) != Some(ticket.expected.clone())
        {
            return Err(CredentialError::Cancelled);
        }
        let signer = result?;
        if state.unlocked.len() >= MAX_UNLOCKED_SESSIONS {
            return Err(CredentialError::Capacity);
        }
        state.unlocked.insert(ticket.operation, signer);
        Ok(UnlockedCredential {
            state: Arc::clone(&self.state),
            generation: ticket.generation,
            operation: ticket.operation,
            public_key: ticket.expected.public_key,
        })
    }
    /// Invalidate tickets and destroy every owned software signing key. An OS
    /// vault can remain unlocked; this does not change OS/account state.
    pub fn lock(&self) -> Result<()> {
        let mut state = lock_state(&self.state)?;
        state.clear();
        state.generation = state
            .generation
            .checked_add(1)
            .ok_or(CredentialError::Capacity)?;
        Ok(())
    }
    /// Deleting local material neither revokes public authority evidence nor
    /// erases historical signatures. The caller must confirm that separately.
    pub fn delete_local(&self, expected: &PendingCredential) -> Result<()> {
        expected.validate()?;
        self.lock()?;
        let result = (|| {
            let mut backend = self.backend.lock().map_err(|_| CredentialError::Storage)?;
            let stored = backend
                .read(expected.slot)?
                .ok_or(CredentialError::Missing)?;
            let _ = decode_record(expected, &stored)?;
            backend.delete(expected.slot)
        })();
        // New tickets may have completed between initial invalidation and the
        // backend call. Always invalidate them, even after a failed deletion.
        self.lock()?;
        result
    }
}
impl<B: SecretStore, E: Entropy> Drop for CredentialManager<B, E> {
    fn drop(&mut self) {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(error) => error.into_inner(),
        };
        state.clear();
        state.generation = state.generation.saturating_add(1);
    }
}
/// An unlocked synchronous Signer adapter whose managed seed is destroyed by
/// lock or handle drop. Wrap with the existing SigningSession for idle expiry;
/// the host supplies lifecycle/timer integration and explicit sensitive intent.
pub struct UnlockedCredential {
    state: Arc<Mutex<SessionState>>,
    generation: u64,
    operation: u64,
    public_key: PublicKey,
}
impl fmt::Debug for UnlockedCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UnlockedCredential([REDACTED])")
    }
}
impl Signer for UnlockedCredential {
    fn public_key(&self) -> PublicKey {
        self.public_key
    }
    fn sign(&mut self, message: &[u8]) -> std::result::Result<Signature, CryptoError> {
        let mut state = lock_state(&self.state).map_err(|_| CryptoError::Locked)?;
        if state.generation != self.generation {
            return Err(CryptoError::Locked);
        }
        state
            .unlocked
            .get_mut(&self.operation)
            .ok_or(CryptoError::Locked)?
            .sign(message)
    }
}
impl Drop for UnlockedCredential {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            state.unlocked.remove(&self.operation);
        }
    }
}

fn owner_bytes(owner: CredentialOwner) -> (u8, [u8; 16]) {
    match owner {
        CredentialOwner::AuthorityRoot => (0, [0; 16]),
        CredentialOwner::Subject(subject) => match subject {
            Subject::User(id) => (1, *id.as_bytes()),
            Subject::Node(id) => (2, *id.as_bytes()),
            Subject::Service(id) => (3, *id.as_bytes()),
        },
    }
}
fn encode_record(expected: &PendingCredential, seed: &[u8; 32]) -> Result<StoredSecret> {
    let mut raw = Zeroizing::new(Vec::with_capacity(RECORD_LEN));
    raw.extend_from_slice(MAGIC);
    raw.extend_from_slice(expected.scope.project.as_bytes());
    let (tag, id) = owner_bytes(expected.scope.owner);
    raw.push(tag);
    raw.extend_from_slice(&id);
    raw.extend_from_slice(expected.scope.node.as_bytes());
    raw.extend_from_slice(expected.public_key.as_bytes());
    raw.extend_from_slice(expected.credential.as_bytes());
    raw.extend_from_slice(seed);
    let mut encoded = vec![0; 2 * RECORD_LEN];
    hex::encode_to_slice(raw.as_slice(), &mut encoded)
        .map_err(|_| CredentialError::InvalidRecord)?;
    StoredSecret::new(encoded)
}
fn decode_record(expected: &PendingCredential, stored: &StoredSecret) -> Result<MemorySigner> {
    let input = stored.as_bytes();
    if input.len() != 2 * RECORD_LEN
        || !input
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    {
        return Err(CredentialError::InvalidRecord);
    }
    let mut raw = Zeroizing::new(vec![0; RECORD_LEN]);
    hex::decode_to_slice(input, raw.as_mut_slice()).map_err(|_| CredentialError::InvalidRecord)?;
    if !raw.starts_with(MAGIC) {
        return Err(CredentialError::InvalidRecord);
    }
    let mut pos = MAGIC.len();
    let (tag, id) = owner_bytes(expected.scope.owner);
    let mut context = Vec::with_capacity(RECORD_LEN - 32 - MAGIC.len());
    context.extend_from_slice(expected.scope.project.as_bytes());
    context.push(tag);
    context.extend_from_slice(&id);
    context.extend_from_slice(expected.scope.node.as_bytes());
    context.extend_from_slice(expected.public_key.as_bytes());
    context.extend_from_slice(expected.credential.as_bytes());
    if raw[pos..pos + context.len()] != context {
        return Err(CredentialError::IdentityMismatch);
    }
    pos += context.len();
    let mut seed = Zeroizing::new([0; 32]);
    seed.copy_from_slice(&raw[pos..]);
    let signer = MemorySigner::from_seed_ref(&seed);
    if signer.public_key() != expected.public_key
        || signer.public_key().credential_id() != expected.credential
    {
        return Err(CredentialError::IdentityMismatch);
    }
    Ok(signer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitb_core::{ServiceId, UserId};
    use std::sync::{
        Barrier,
        atomic::{AtomicBool, Ordering},
    };

    #[derive(Default)]
    struct FakeData {
        values: BTreeMap<LocalSlot, Vec<u8>>,
        reads: usize,
        writes: usize,
        fail_read: bool,
        fail_write_after_persist: bool,
        corrupt_write: bool,
        ambiguous: bool,
        on_delete: Option<Box<dyn FnOnce() + Send>>,
    }
    struct Pause {
        enabled: AtomicBool,
        entered: Barrier,
        resume: Barrier,
    }
    impl Pause {
        fn new() -> Self {
            Self {
                enabled: AtomicBool::new(false),
                entered: Barrier::new(2),
                resume: Barrier::new(2),
            }
        }
    }
    struct FakeStore {
        data: Arc<Mutex<FakeData>>,
        pause: Arc<Pause>,
    }
    impl SecretStore for FakeStore {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                protection: SecretProtection::InMemoryTestOnly,
                creation: CreationGuarantee::ExclusiveCreate,
                persistent: false,
                nonextractable_signing: false,
                per_use_human_presence: false,
            }
        }
        fn read(&mut self, slot: LocalSlot) -> Result<Option<StoredSecret>> {
            if self.pause.enabled.swap(false, Ordering::SeqCst) {
                self.pause.entered.wait();
                self.pause.resume.wait();
            }
            let mut d = self.data.lock().unwrap();
            d.reads += 1;
            if d.ambiguous {
                return Err(CredentialError::Ambiguous);
            }
            if d.fail_read {
                return Err(CredentialError::Storage);
            }
            d.values
                .get(&slot)
                .map(|v| StoredSecret::new(v.clone()))
                .transpose()
        }
        fn create(&mut self, slot: LocalSlot, value: &StoredSecret) -> Result<()> {
            let mut d = self.data.lock().unwrap();
            d.writes += 1;
            if d.values.contains_key(&slot) {
                return Err(CredentialError::Collision);
            }
            let mut value = value.as_bytes().to_vec();
            if d.corrupt_write {
                value[0] = b'0';
            }
            d.values.insert(slot, value);
            if d.fail_write_after_persist {
                Err(CredentialError::Storage)
            } else {
                Ok(())
            }
        }
        fn delete(&mut self, slot: LocalSlot) -> Result<()> {
            let hook = {
                let mut data = self.data.lock().unwrap();
                data.values.remove(&slot).ok_or(CredentialError::Missing)?;
                data.on_delete.take()
            };
            if let Some(hook) = hook {
                hook();
            }
            Ok(())
        }
    }
    struct TestEntropy {
        next: u8,
        calls: usize,
        fail_on: Option<usize>,
    }
    impl Entropy for TestEntropy {
        fn fill(&mut self, bytes: &mut [u8]) -> Result<()> {
            self.calls += 1;
            bytes.fill(self.next);
            self.next = self.next.wrapping_add(1);
            if self.fail_on == Some(self.calls) {
                Err(CredentialError::Entropy)
            } else {
                Ok(())
            }
        }
    }
    type Manager = CredentialManager<FakeStore, TestEntropy>;
    fn fixture() -> (Arc<Manager>, Arc<Mutex<FakeData>>, Arc<Pause>) {
        let data = Arc::new(Mutex::new(FakeData::default()));
        let pause = Arc::new(Pause::new());
        (
            Arc::new(CredentialManager::new(
                FakeStore {
                    data: Arc::clone(&data),
                    pause: Arc::clone(&pause),
                },
                TestEntropy {
                    next: 1,
                    calls: 0,
                    fail_on: None,
                },
            )),
            data,
            pause,
        )
    }
    fn scope() -> CredentialScope {
        CredentialScope {
            project: ProjectId::from_bytes([1; 16]),
            owner: CredentialOwner::Subject(Subject::User(UserId::from_bytes([2; 16]))),
            node: NodeId::from_bytes([3; 16]),
        }
    }
    fn unlocked(manager: &Manager, pending: &PendingCredential) -> UnlockedCredential {
        manager
            .unlock_prepared(manager.prepare_unlock(pending).unwrap())
            .unwrap()
    }

    #[test]
    fn pending_is_local_and_unlock_signs_exact_bytes() {
        let (m, d, _) = fixture();
        let prepared = m.prepare_creation(scope()).unwrap();
        assert_eq!(d.lock().unwrap().writes, 0);
        let pending = m.persist_pending(&prepared).unwrap();
        assert_eq!(pending.scope(), scope());
        assert_eq!(
            pending.credential_id(),
            pending.public_key().credential_id()
        );
        let mut signer = unlocked(&m, &pending);
        let signature = signer.sign(b"bound intent").unwrap();
        pending
            .public_key()
            .verify(b"bound intent", &signature)
            .unwrap();
        assert!(
            pending
                .public_key()
                .verify(b"changed intent", &signature)
                .is_err()
        );
        assert_eq!(
            m.capabilities().unwrap().protection,
            SecretProtection::InMemoryTestOnly
        );
    }
    #[test]
    fn entropy_failure_and_partial_output_never_touch_storage() {
        for fail in [1, 2] {
            let (m, d, _) = fixture();
            m.entropy.lock().unwrap().fail_on = Some(fail);
            assert_eq!(
                m.create_pending(scope()).unwrap_err(),
                CredentialError::Entropy
            );
            let d = d.lock().unwrap();
            assert_eq!((d.reads, d.writes, d.values.len()), (0, 0, 0));
        }
    }
    #[test]
    fn observed_collision_and_ambiguity_do_not_overwrite() {
        let (m, d, _) = fixture();
        let prepared = m.prepare_creation(scope()).unwrap();
        let pending = m.persist_pending(&prepared).unwrap();
        let original = d.lock().unwrap().values[&pending.slot()].clone();
        assert_eq!(
            m.persist_pending(&prepared).unwrap_err(),
            CredentialError::Collision
        );
        assert_eq!(d.lock().unwrap().writes, 1);
        assert_eq!(d.lock().unwrap().values[&pending.slot()], original);
        d.lock().unwrap().ambiguous = true;
        assert_eq!(
            m.persist_pending(&m.prepare_creation(scope()).unwrap())
                .unwrap_err(),
            CredentialError::Ambiguous
        );
        assert_eq!(d.lock().unwrap().writes, 1);
    }
    #[test]
    fn uncertain_persistence_preserves_public_recovery_handle_without_deletion() {
        let (m, d, _) = fixture();
        let prepared = m.prepare_creation(scope()).unwrap();
        let pending = prepared.metadata().clone();
        d.lock().unwrap().fail_write_after_persist = true;
        assert_eq!(
            m.persist_pending(&prepared).unwrap_err(),
            CredentialError::Storage
        );
        assert!(d.lock().unwrap().values.contains_key(&pending.slot()));
        let mut recovered = unlocked(&m, &pending);
        assert!(recovered.sign(b"explicit recovery").is_ok());
    }
    #[test]
    fn readback_corruption_cannot_acknowledge_creation() {
        let (m, d, _) = fixture();
        d.lock().unwrap().corrupt_write = true;
        assert_eq!(
            m.create_pending(scope()).unwrap_err(),
            CredentialError::InvalidRecord
        );
        assert_eq!(d.lock().unwrap().values.len(), 1);
    }
    #[test]
    fn reopened_handle_needs_exact_sealed_scope_and_public_key() {
        let (m, _, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let mut cases = Vec::new();
        let mut wrong = scope();
        wrong.project = ProjectId::from_bytes([4; 16]);
        cases.push(wrong);
        let mut wrong = scope();
        wrong.node = NodeId::from_bytes([4; 16]);
        cases.push(wrong);
        let mut wrong = scope();
        wrong.owner = CredentialOwner::Subject(Subject::Service(ServiceId::from_bytes([2; 16])));
        cases.push(wrong);
        for wrong in cases {
            let handle =
                PendingCredential::from_local_configuration(p.slot(), wrong, p.public_key());
            assert_eq!(
                m.unlock_prepared(m.prepare_unlock(&handle).unwrap())
                    .unwrap_err(),
                CredentialError::IdentityMismatch
            );
        }
        let other = MemorySigner::from_seed([9; 32]).public_key();
        let handle = PendingCredential::from_local_configuration(p.slot(), scope(), other);
        assert_eq!(
            m.unlock_prepared(m.prepare_unlock(&handle).unwrap())
                .unwrap_err(),
            CredentialError::IdentityMismatch
        );
    }
    #[test]
    fn malformed_version_case_length_and_seed_substitution_fail_closed() {
        let (m, d, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let original = d.lock().unwrap().values[&p.slot()].clone();
        for variant in 0..5 {
            let mut bytes = original.clone();
            match variant {
                0 => bytes.pop().map(|_| ()).unwrap(),
                1 => bytes.extend_from_slice(b"00"),
                2 => bytes[0] = b'A',
                3 => bytes[0] = b'0',
                _ => {
                    let n = bytes.len();
                    bytes[n - 2] = b'0';
                    bytes[n - 1] = b'0';
                }
            };
            d.lock().unwrap().values.insert(p.slot(), bytes);
            assert!(m.unlock_prepared(m.prepare_unlock(&p).unwrap()).is_err());
        }
        d.lock().unwrap().values.insert(p.slot(), original);
        assert!(unlocked(&m, &p).sign(b"restored").is_ok());
    }
    #[test]
    fn lock_drops_all_managed_keys_and_invalidates_pending_tickets() {
        let (m, _, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let mut signer = unlocked(&m, &p);
        let ticket = m.prepare_unlock(&p).unwrap();
        m.lock().unwrap();
        assert_eq!(signer.sign(b"after lock"), Err(CryptoError::Locked));
        assert!(m.state.lock().unwrap().unlocked.is_empty());
        assert_eq!(
            m.unlock_prepared(ticket).unwrap_err(),
            CredentialError::Cancelled
        );
    }
    #[test]
    fn dropping_handle_and_manager_revokes_existing_signing_access() {
        let (m, _, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let signer = unlocked(&m, &p);
        assert_eq!(m.state.lock().unwrap().unlocked.len(), 1);
        drop(signer);
        assert!(m.state.lock().unwrap().unlocked.is_empty());
        let mut signer = unlocked(&m, &p);
        drop(m);
        assert_eq!(signer.sign(b"after owner drop"), Err(CryptoError::Locked));
    }
    #[test]
    fn cancelled_and_duplicate_tickets_do_not_install_keys() {
        let (m, _, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let ticket = m.prepare_unlock(&p).unwrap();
        m.cancel(&ticket).unwrap();
        assert_eq!(
            m.unlock_prepared(ticket).unwrap_err(),
            CredentialError::Cancelled
        );
        let ticket = m.prepare_unlock(&p).unwrap();
        let copy = ticket.clone();
        let _signer = m.unlock_prepared(ticket).unwrap();
        assert_eq!(
            m.unlock_prepared(copy).unwrap_err(),
            CredentialError::Cancelled
        );
    }
    #[test]
    fn cancellation_and_lock_reject_late_blocking_unlock_results() {
        for lock in [false, true] {
            let (m, _, pause) = fixture();
            let p = m.create_pending(scope()).unwrap();
            let ticket = m.prepare_unlock(&p).unwrap();
            let worker_ticket = ticket.clone();
            pause.enabled.store(true, Ordering::SeqCst);
            let owner = Arc::clone(&m);
            let worker = std::thread::spawn(move || owner.unlock_prepared(worker_ticket));
            pause.entered.wait();
            if lock {
                m.lock().unwrap();
            } else {
                m.cancel(&ticket).unwrap();
            }
            pause.resume.wait();
            assert_eq!(
                worker.join().unwrap().unwrap_err(),
                CredentialError::Cancelled
            );
            assert!(m.state.lock().unwrap().unlocked.is_empty());
        }
    }
    #[test]
    fn failed_read_consumes_ticket_and_does_not_unlock() {
        let (m, d, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let ticket = m.prepare_unlock(&p).unwrap();
        let copy = ticket.clone();
        d.lock().unwrap().fail_read = true;
        assert_eq!(
            m.unlock_prepared(ticket).unwrap_err(),
            CredentialError::Storage
        );
        d.lock().unwrap().fail_read = false;
        assert_eq!(
            m.unlock_prepared(copy).unwrap_err(),
            CredentialError::Cancelled
        );
    }
    #[test]
    fn fixed_capacity_and_counter_exhaustion_fail_closed() {
        let (m, _, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let mut tickets = Vec::new();
        for _ in 0..MAX_PREPARED_OPERATIONS {
            tickets.push(m.prepare_unlock(&p).unwrap());
        }
        assert_eq!(m.prepare_unlock(&p).unwrap_err(), CredentialError::Capacity);
        for t in &tickets {
            m.cancel(t).unwrap();
        }
        m.state.lock().unwrap().next_operation = u64::MAX;
        assert_eq!(m.prepare_unlock(&p).unwrap_err(), CredentialError::Capacity);
    }
    #[test]
    fn deletion_is_explicit_and_mismatched_identity_cannot_delete() {
        let (m, d, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let mut wrong = scope();
        wrong.node = NodeId::from_bytes([8; 16]);
        let wrong = PendingCredential::from_local_configuration(p.slot(), wrong, p.public_key());
        assert_eq!(
            m.delete_local(&wrong),
            Err(CredentialError::IdentityMismatch)
        );
        assert_eq!(d.lock().unwrap().values.len(), 1);
        m.delete_local(&p).unwrap();
        assert!(d.lock().unwrap().values.is_empty());
        assert_eq!(
            m.unlock_prepared(m.prepare_unlock(&p).unwrap())
                .unwrap_err(),
            CredentialError::Missing
        );
    }
    #[test]
    fn public_slot_parser_and_debug_never_accept_paths_or_reveal_secrets() {
        let (m, d, _) = fixture();
        let prepared = m.prepare_creation(scope()).unwrap();
        let p = m.persist_pending(&prepared).unwrap();
        let mut signer = unlocked(&m, &p);
        assert_eq!(LocalSlot::from_hex(&p.slot().to_hex()).unwrap(), p.slot());
        for invalid in ["", "../vault", "/tmp/key", &"A".repeat(64)] {
            assert!(LocalSlot::from_hex(invalid).is_err());
        }
        let secret = StoredSecret::new(d.lock().unwrap().values[&p.slot()].clone()).unwrap();
        let debug = format!("{m:?} {prepared:?} {secret:?} {signer:?}");
        assert!(!debug.contains(&hex::encode([1; 32])));
        assert!(debug.contains("REDACTED"));
        assert!(signer.sign(b"still usable").is_ok());
        assert_eq!(
            StoredSecret::new(vec![0; MAX_SECRET_RECORD_BYTES + 1]).unwrap_err(),
            CredentialError::InvalidRecord
        );
    }
    #[test]
    fn tickets_are_bound_to_the_issuing_manager_even_with_identical_local_metadata() {
        let (first, _, _) = fixture();
        let (second, _, _) = fixture();
        let p = first.create_pending(scope()).unwrap();
        let q = second.create_pending(scope()).unwrap();
        assert_eq!(p, q);
        let foreign = first.prepare_unlock(&p).unwrap();
        let local = second.prepare_unlock(&q).unwrap();
        assert_eq!(second.cancel(&foreign), Err(CredentialError::Cancelled));
        assert_eq!(
            second.unlock_prepared(foreign).unwrap_err(),
            CredentialError::Cancelled
        );
        assert!(second.unlock_prepared(local).is_ok());
    }
    #[test]
    fn idle_session_expiry_drops_its_managed_provider() {
        use gitb_core::identity::crypto::SigningSession;
        use std::time::Duration;
        let (m, _, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let signer = unlocked(&m, &p);
        let mut session =
            SigningSession::new(signer, Duration::ZERO, Duration::from_secs(5)).unwrap();
        assert!(session.sign_at(Duration::from_secs(1), b"active").is_ok());
        assert_eq!(
            session.expire_at(Duration::from_secs(6)),
            Err(CryptoError::Expired)
        );
        assert!(m.state.lock().unwrap().unlocked.is_empty());
        assert_eq!(
            session.sign_at(Duration::from_secs(7), b"expired"),
            Err(CryptoError::Locked)
        );
    }
    #[test]
    fn authority_root_and_action_owners_cannot_substitute_for_each_other() {
        let (m, _, _) = fixture();
        let mut root_scope = scope();
        root_scope.owner = CredentialOwner::AuthorityRoot;
        let root = m.create_pending(root_scope).unwrap();
        let wrong =
            PendingCredential::from_local_configuration(root.slot(), scope(), root.public_key());
        assert_eq!(
            m.unlock_prepared(m.prepare_unlock(&wrong).unwrap())
                .unwrap_err(),
            CredentialError::IdentityMismatch
        );
        let user = m.create_pending(scope()).unwrap();
        let wrong =
            PendingCredential::from_local_configuration(user.slot(), root_scope, user.public_key());
        assert_eq!(
            m.unlock_prepared(m.prepare_unlock(&wrong).unwrap())
                .unwrap_err(),
            CredentialError::IdentityMismatch
        );
        assert!(unlocked(&m, &root).sign(b"confirmed root control").is_ok());
    }
    #[test]
    fn deletion_invalidates_an_unlock_completed_during_the_backend_call() {
        let (m, d, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let state = Arc::clone(&m.state);
        d.lock().unwrap().on_delete = Some(Box::new(move || {
            state
                .lock()
                .unwrap()
                .unlocked
                .insert(u64::MAX, MemorySigner::from_seed_ref(&[0x51; 32]));
        }));
        m.delete_local(&p).unwrap();
        assert!(m.state.lock().unwrap().unlocked.is_empty());
        assert!(m.state.lock().unwrap().pending.is_empty());
        assert!(d.lock().unwrap().values.is_empty());
    }
    #[test]
    fn poisoned_lifecycle_state_destroys_keys_and_fails_closed() {
        let (m, _, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let mut signer = unlocked(&m, &p);
        let owner = Arc::clone(&m);
        let _ = std::thread::spawn(move || {
            let _guard = owner.state.lock().unwrap();
            panic!("injected lifecycle fault")
        })
        .join();
        assert_eq!(signer.sign(b"poisoned"), Err(CryptoError::Locked));
        assert_eq!(m.lock(), Err(CredentialError::Locked));
        match m.state.lock() {
            Err(error) => assert!(error.into_inner().unlocked.is_empty()),
            Ok(_) => panic!("expected poison"),
        };
    }
    #[test]
    fn only_public_metadata_serializes_with_strict_unknown_fields_and_slot_encoding() {
        let (m, _, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let value = serde_json::to_value(&p).unwrap();
        let decoded: PendingCredential = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(decoded, p);
        assert!(!serde_json::to_string(&p).unwrap().contains("seed"));
        let mut unknown = value.clone();
        unknown
            .as_object_mut()
            .unwrap()
            .insert("seed".to_string(), serde_json::json!("forbidden"));
        assert!(serde_json::from_value::<PendingCredential>(unknown).is_err());
        let mut upper = value.clone();
        upper["slot"] = serde_json::json!("AB".repeat(32));
        assert!(serde_json::from_value::<PendingCredential>(upper).is_err());
        let mut wrong_scope = value;
        wrong_scope["scope"]["ignored"] = serde_json::json!(true);
        assert!(serde_json::from_value::<PendingCredential>(wrong_scope).is_err());
    }
    #[test]
    fn inconsistent_public_descriptor_fails_before_any_store_access() {
        let (m, d, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let mut value = serde_json::to_value(&p).unwrap();
        value["credential"] = serde_json::json!("00".repeat(32));
        let invalid: PendingCredential = serde_json::from_value(value).unwrap();
        let reads = d.lock().unwrap().reads;
        assert_eq!(invalid.validate(), Err(CredentialError::IdentityMismatch));
        assert_eq!(
            m.prepare_unlock(&invalid).unwrap_err(),
            CredentialError::IdentityMismatch
        );
        assert_eq!(
            m.delete_local(&invalid),
            Err(CredentialError::IdentityMismatch)
        );
        assert_eq!(d.lock().unwrap().reads, reads);
    }
    #[test]
    fn encoded_record_matches_independent_fixed_layout() {
        let (m, d, _) = fixture();
        let p = m.create_pending(scope()).unwrap();
        let stored = d.lock().unwrap().values[&p.slot()].clone();
        let mut expected = b"gitb-sealed-ed25519-v1\0".to_vec();
        expected.extend_from_slice(&[1; 16]);
        expected.push(1);
        expected.extend_from_slice(&[2; 16]);
        expected.extend_from_slice(&[3; 16]);
        expected.extend_from_slice(p.public_key().as_bytes());
        expected.extend_from_slice(p.credential_id().as_bytes());
        expected.extend_from_slice(&[1; 32]);
        assert_eq!(stored, hex::encode(expected).into_bytes());
    }
}
