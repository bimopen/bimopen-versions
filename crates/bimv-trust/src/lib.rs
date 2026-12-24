// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent host-local root pins, policy floors, and crash-safe policy intents.
//!
//! This store trusts the operating-system account and its protected directory.
//! It does not resist an administrator or same-account attacker replacing the
//! entire store, prove unseen freshness, or establish shared admission.

mod protection;
pub mod repository;
pub mod storage_recovery;
pub(crate) mod witness;

use bimv_core::identity::{
    crypto::PublicKey,
    policy::{ControlChange, SignedControlRecord, TrustAnchor},
    trust::{
        RootFingerprint, TrustEnrollment, TrustPin, TrustPinRecord, VerifiedCheckpointAdvance,
    },
};
use bimv_core::{ContentId, DomainId, ProjectId};
use redb::{
    Database, ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition, TableHandle,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use thiserror::Error;

const META: TableDefinition<&str, &[u8]> = TableDefinition::new("trust_metadata");
const PINS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("trust_pins");
const PENDING: TableDefinition<&[u8], &[u8]> = TableDefinition::new("trust_pending");
const RECEIPTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("trust_receipts");
const FORMAT: &[u8] = b"bimv-independent-host-trust-v1";
const FILE_NAME: &str = "trust.redb";
const WITNESS_NAME: &str = "head-witness.json";
pub const MAX_PINS: u64 = 65_536;
pub const MAX_RECEIPTS: u64 = 100_000;
pub const MAX_OPERATION_DOMAINS: usize = 1_024;
pub const MAX_OPERATION_BYTES: usize = 4 * 1_024 * 1_024;
const MAX_PENDING_BYTES: usize = MAX_OPERATION_BYTES + 2 * 1_024 * 1_024;

#[derive(Debug, Error)]
pub enum Error {
    #[error("host trust store is busy")]
    Busy,
    #[error("host trust protection failed: {0}")]
    Protection(&'static str),
    #[error("host trust store data is invalid: {0}")]
    Integrity(&'static str),
    #[error("host trust input is invalid: {0}")]
    Invalid(&'static str),
    #[error("host trust state changed; reload verified context")]
    Conflict,
    #[error("project has an unresolved durable policy operation")]
    Pending,
    #[error("root has not been independently enrolled for this domain")]
    Unpinned,
    #[error("host trust store limit exceeded")]
    Limit,
    #[error("host trust storage failed: {0}")]
    Storage(String),
    #[error(transparent)]
    Trust(#[from] bimv_core::identity::trust::TrustError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
pub type Result<T> = std::result::Result<T, Error>;

/// Exact bounded public inputs needed to retry a policy write. No filesystem
/// locations, provider handles, secrets, or arbitrary opaque payloads are stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum PendingPolicyOperation {
    AppendControl {
        #[serde(with = "anchor_json")]
        anchor: TrustAnchor,
        remembered: Option<ContentId>,
        expected_policy: ContentId,
        record: SignedControlRecord,
    },
    RegisterAuthority {
        #[serde(with = "anchor_json")]
        anchor: TrustAnchor,
        activation: Option<SignedControlRecord>,
    },
    ActivateCredentialLifecycle {
        project: ProjectId,
        activations: Vec<SignedControlRecord>,
    },
}

impl PendingPolicyOperation {
    pub fn project(&self) -> ProjectId {
        match self {
            Self::AppendControl { anchor, .. } | Self::RegisterAuthority { anchor, .. } => {
                anchor.project()
            }
            Self::ActivateCredentialLifecycle { project, .. } => *project,
        }
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.targets()?;
        encode(self, MAX_OPERATION_BYTES)
    }
    pub fn id(&self) -> Result<ContentId> {
        let mut bytes = b"bimv/host-trust/policy-operation/v1\0".to_vec();
        bytes.extend_from_slice(&self.canonical_bytes()?);
        Ok(ContentId::hash(&bytes))
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let value: Self = decode(bytes, MAX_OPERATION_BYTES)?;
        value.targets()?;
        Ok(value)
    }
    /// Domain -> (root when explicit, expected previous, exact target, increment).
    fn targets(&self) -> Result<BTreeMap<DomainId, OperationTarget>> {
        let mut output = BTreeMap::new();
        match self {
            Self::AppendControl {
                anchor,
                expected_policy,
                record,
                ..
            } => {
                check_control(record, anchor.project(), anchor.domain())?;
                if record.record.previous != *expected_policy {
                    return Err(Error::Invalid("control expectation mismatch"));
                }
                output.insert(
                    anchor.domain(),
                    OperationTarget {
                        root: Some(*anchor.root()),
                        previous: *expected_policy,
                        head: record.id().map_err(policy)?,
                        sequence: Some(record.record.sequence),
                    },
                );
            }
            Self::RegisterAuthority { anchor, activation } => {
                let (head, sequence) = if let Some(record) = activation {
                    check_control(record, anchor.project(), anchor.domain())?;
                    if record.record.sequence != 1
                        || record.record.previous != anchor.head()
                        || !matches!(record.record.change, ControlChange::RequireCredentialProofs)
                    {
                        return Err(Error::Invalid("invalid authority activation"));
                    }
                    (record.id().map_err(policy)?, 1)
                } else {
                    (anchor.head(), 0)
                };
                output.insert(
                    anchor.domain(),
                    OperationTarget {
                        root: Some(*anchor.root()),
                        previous: anchor.head(),
                        head,
                        sequence: Some(sequence),
                    },
                );
            }
            Self::ActivateCredentialLifecycle {
                project,
                activations,
            } => {
                if activations.is_empty() || activations.len() > MAX_OPERATION_DOMAINS {
                    return Err(Error::Limit);
                }
                for record in activations {
                    check_control(record, *project, record.record.domain)?;
                    if !matches!(record.record.change, ControlChange::RequireCredentialProofs) {
                        return Err(Error::Invalid("activation must require credential proofs"));
                    }
                    if output
                        .insert(
                            record.record.domain,
                            OperationTarget {
                                root: None,
                                previous: record.record.previous,
                                head: record.id().map_err(policy)?,
                                sequence: Some(record.record.sequence),
                            },
                        )
                        .is_some()
                    {
                        return Err(Error::Invalid("duplicate activation domain"));
                    }
                }
            }
        }
        Ok(output)
    }
}
struct OperationTarget {
    root: Option<PublicKey>,
    previous: ContentId,
    head: ContentId,
    sequence: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingIntent {
    pub id: ContentId,
    pub operation: PendingPolicyOperation,
    pub targets: Vec<TrustPinRecord>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompletionReceipt {
    pub id: ContentId,
    pub project: ProjectId,
    pub operation_targets: Vec<TrustPinRecord>,
    /// Original completion floors; later observations never rewrite this receipt.
    pub targets: Vec<TrustPinRecord>,
    pub local_durable_host_trust: bool,
}
#[derive(Clone, Debug, Serialize)]
pub struct StoreStatus {
    pub generation: u64,
    pub pins: Vec<TrustPinRecord>,
    pub pending: Vec<PendingIntent>,
}

/// A validated location, not a long-lived exclusive database owner. Opening a
/// store never creates or enrolls one. Acquire a short guard around local writes;
/// release it before any provider prompt or network operation.
#[derive(Clone, Debug)]
pub struct TrustStore {
    path: PathBuf,
}

/// Global local-store ownership. The database lock serializes all projects and
/// floors while a coordinator makes a local repository write; pending intents
/// provide recovery when the process dies between the two durable stores.
pub struct StoreGuard {
    path: PathBuf,
    db: Database,
    poisoned: std::sync::atomic::AtomicBool,
}

impl TrustStore {
    pub fn create_new(path: impl AsRef<Path>) -> Result<Self> {
        let path = protection::create_directory(path.as_ref())?;
        let file = protection::create_file(&path.join(FILE_NAME))?;
        let db = Database::builder()
            .set_cache_size(4 * 1_024 * 1_024)
            .create_file(file)
            .map_err(database)?;
        let mut tx = db.begin_write().map_err(storage)?;
        tx.set_durability(redb::Durability::Immediate)
            .map_err(storage)?;
        tx.set_two_phase_commit(true);
        tx.open_table(PINS).map_err(storage)?;
        tx.open_table(PENDING).map_err(storage)?;
        tx.open_table(RECEIPTS).map_err(storage)?;
        {
            let mut meta = tx.open_table(META).map_err(storage)?;
            meta.insert("format", FORMAT).map_err(storage)?;
            meta.insert("generation", 0u64.to_be_bytes().as_slice())
                .map_err(storage)?;
            let mut identity = [0; 32];
            getrandom::fill(&mut identity)
                .map_err(|_| Error::Protection("account-store identity entropy unavailable"))?;
            meta.insert("identity", identity.as_slice())
                .map_err(storage)?;
            witness::write_initial(&path, ContentId::from_bytes(identity))?;
        }
        tx.commit().map_err(storage)?;
        protection::sync_directory(&path)?;
        protection::sync_directory(path.parent().ok_or(Error::Protection("missing parent"))?)?;
        drop(db);
        Self::open_existing(path)
    }
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self> {
        let path = protection::validate_directory(path.as_ref())?;
        let store = Self { path };
        drop(store.guard()?);
        Ok(store)
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn guard(&self) -> Result<StoreGuard> {
        protection::validate_directory(&self.path)?;
        let _preopen_witness = witness::read(&self.path)?;
        let file = protection::open_file(&self.path.join(FILE_NAME))?;
        // Builder's file API also accepts empty files; explicitly refuse them.
        if file.metadata()?.len() < 512 {
            return Err(Error::Integrity("missing database header"));
        }
        let db = Database::builder()
            .set_cache_size(4 * 1_024 * 1_024)
            .create_file(file)
            .map_err(database)?;
        let guard = StoreGuard {
            path: self.path.clone(),
            db,
            poisoned: std::sync::atomic::AtomicBool::new(false),
        };
        guard.validate_schema()?;
        // Another short owner may have completed between the pre-open check
        // and lock acquisition. Re-read only after exclusive ownership exists.
        guard.reconcile(witness::read(&self.path)?)?;
        Ok(guard)
    }
    pub fn bootstrap(
        &self,
        enrollment: &TrustEnrollment,
        fingerprint: RootFingerprint,
        confirmation: ContentId,
    ) -> Result<TrustPin> {
        self.guard()?
            .bootstrap(enrollment, fingerprint, confirmation)
    }
    pub fn pin(&self, project: ProjectId, domain: DomainId) -> Result<TrustPin> {
        self.guard()?.pin(project, domain)
    }
    pub fn recovery_pin(&self, project: ProjectId, domain: DomainId) -> Result<TrustPin> {
        self.guard()?.recovery_pin(project, domain)
    }
    pub fn pins(&self, project: ProjectId) -> Result<Vec<TrustPin>> {
        self.guard()?.pins(project)
    }
    pub fn recovery_pins(&self, project: ProjectId) -> Result<Vec<TrustPin>> {
        self.guard()?.recovery_pins(project)
    }
    pub fn advance(&self, verified: &VerifiedCheckpointAdvance) -> Result<TrustPin> {
        self.guard()?.advance(verified)
    }
    pub fn pending(&self, project: ProjectId) -> Result<Option<PendingIntent>> {
        self.guard()?.pending(project)
    }
    pub fn receipt(&self, id: ContentId) -> Result<Option<CompletionReceipt>> {
        self.guard()?.receipt(id)
    }
    pub fn status(&self) -> Result<StoreStatus> {
        self.guard()?.status()
    }
    pub fn stage(
        &self,
        operation: PendingPolicyOperation,
        observed: &[VerifiedCheckpointAdvance],
        projected: &[VerifiedCheckpointAdvance],
    ) -> Result<PendingIntent> {
        self.guard()?.stage(operation, observed, projected)
    }
    pub fn finalize(
        &self,
        id: ContentId,
        actual: &[VerifiedCheckpointAdvance],
    ) -> Result<CompletionReceipt> {
        self.guard()?.finalize(id, actual)
    }
}

impl StoreGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }
    fn validate_schema(&self) -> Result<()> {
        let tx = self.db.begin_read().map_err(storage)?;
        if tx.list_multimap_tables().map_err(storage)?.next().is_some() {
            return Err(Error::Integrity("unexpected multimap table"));
        }
        let names: BTreeSet<_> = tx
            .list_tables()
            .map_err(storage)?
            .map(|table| table.name().to_owned())
            .collect();
        let expected: BTreeSet<_> = [
            "trust_metadata",
            "trust_pins",
            "trust_pending",
            "trust_receipts",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        if names != expected {
            return Err(Error::Integrity("unknown or incomplete schema"));
        }
        let meta = tx.open_table(META).map_err(storage)?;
        if meta.len().map_err(storage)? != 3
            || meta
                .get("format")
                .map_err(storage)?
                .is_none_or(|value| value.value() != FORMAT)
        {
            return Err(Error::Integrity("unknown trust format"));
        }
        read_generation(&meta)?;
        witness::read_identity(&meta)?;
        if tx
            .open_table(PINS)
            .map_err(storage)?
            .len()
            .map_err(storage)?
            > MAX_PINS
            || tx
                .open_table(PENDING)
                .map_err(storage)?
                .len()
                .map_err(storage)?
                > MAX_PINS
            || tx
                .open_table(RECEIPTS)
                .map_err(storage)?
                .len()
                .map_err(storage)?
                > receipt_limit()
        {
            return Err(Error::Limit);
        }
        let retained = tx
            .open_table(RECEIPTS)
            .map_err(storage)?
            .len()
            .map_err(storage)?;
        let reserved = tx
            .open_table(PENDING)
            .map_err(storage)?
            .len()
            .map_err(storage)?;
        if retained
            .checked_add(reserved)
            .is_none_or(|count| count > receipt_limit())
        {
            return Err(Error::Limit);
        }
        Ok(())
    }
    pub fn generation(&self) -> Result<u64> {
        self.check_health()?;
        let tx = self.db.begin_read().map_err(storage)?;
        read_generation(&tx.open_table(META).map_err(storage)?)
    }
    pub fn require_generation(&self, expected: u64) -> Result<()> {
        self.check_health()?;
        if self.generation()? != expected {
            Err(Error::Conflict)
        } else {
            Ok(())
        }
    }
    pub fn bootstrap(
        &self,
        enrollment: &TrustEnrollment,
        fingerprint: RootFingerprint,
        confirmation: ContentId,
    ) -> Result<TrustPin> {
        self.check_health()?;
        let pin = enrollment.confirm(fingerprint, confirmation)?;
        let bytes = pin.record().canonical_bytes()?;
        let mut tx = self.db.begin_write().map_err(storage)?;
        tx.set_durability(redb::Durability::Immediate)
            .map_err(storage)?;
        tx.set_two_phase_commit(true);
        require_no_pending(&tx, pin.project())?;
        {
            let mut pins = tx.open_table(PINS).map_err(storage)?;
            let key = pin_key(pin.project(), pin.domain());
            if let Some(existing) = pins.get(key.as_slice()).map_err(storage)? {
                let existing = decode_pin(key.as_slice(), existing.value())?;
                if existing.root() != pin.root() {
                    return Err(Error::Conflict);
                }
                return Ok(existing);
            }
            if pins.len().map_err(storage)? == MAX_PINS {
                return Err(Error::Limit);
            }
            pins.insert(key.as_slice(), bytes.as_slice())
                .map_err(storage)?;
        }
        bump(&tx)?;
        self.commit(tx, vec![witness::RowKey::Pin(pin.project(), pin.domain())])?;
        Ok(pin)
    }
    pub fn pin(&self, project: ProjectId, domain: DomainId) -> Result<TrustPin> {
        self.check_health()?;
        let tx = self.db.begin_read().map_err(storage)?;
        if tx
            .open_table(PENDING)
            .map_err(storage)?
            .get(project.as_bytes().as_slice())
            .map_err(storage)?
            .is_some()
        {
            return Err(Error::Pending);
        }
        load_pin(&tx.open_table(PINS).map_err(storage)?, project, domain)
    }
    /// Only for a recovery coordinator that also enforces the retained barrier.
    pub fn recovery_pin(&self, project: ProjectId, domain: DomainId) -> Result<TrustPin> {
        self.check_health()?;
        let tx = self.db.begin_read().map_err(storage)?;
        load_pin(&tx.open_table(PINS).map_err(storage)?, project, domain)
    }
    pub fn pins(&self, project: ProjectId) -> Result<Vec<TrustPin>> {
        self.check_health()?;
        if self.pending(project)?.is_some() {
            return Err(Error::Pending);
        }
        self.recovery_pins(project)
    }
    pub fn recovery_pins(&self, project: ProjectId) -> Result<Vec<TrustPin>> {
        self.check_health()?;
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(PINS).map_err(storage)?;
        let mut pins = Vec::new();
        for entry in table.iter().map_err(storage)? {
            let (key, value) = entry.map_err(storage)?;
            let pin = decode_pin(key.value(), value.value())?;
            if pin.project() == project {
                pins.push(pin);
            }
        }
        Ok(pins)
    }
    pub fn advance(&self, verified: &VerifiedCheckpointAdvance) -> Result<TrustPin> {
        self.check_health()?;
        let mut tx = self.db.begin_write().map_err(storage)?;
        tx.set_durability(redb::Durability::Immediate)
            .map_err(storage)?;
        tx.set_two_phase_commit(true);
        require_no_pending(&tx, verified.prior().project())?;
        {
            let mut pins = tx.open_table(PINS).map_err(storage)?;
            let current = load_pin(&pins, verified.prior().project(), verified.prior().domain())?;
            if current == *verified.next() {
                return Ok(current);
            }
            compare_pin(&pins, verified.prior())?;
            if verified.prior() == verified.next() {
                return Ok(verified.next().clone());
            }
            save_pin(&mut pins, verified.next())?;
        }
        bump(&tx)?;
        self.commit(
            tx,
            vec![witness::RowKey::Pin(
                verified.prior().project(),
                verified.prior().domain(),
            )],
        )?;
        Ok(verified.next().clone())
    }
    /// Recovery may learn valid new policy even when the retained operation
    /// subsequently fails. Keep its exact barrier and inputs; otherwise a later
    /// older repository could erase knowledge of a competing revocation.
    pub(crate) fn learn_pending_checkpoint(
        &self,
        id: ContentId,
        verified: &VerifiedCheckpointAdvance,
    ) -> Result<TrustPin> {
        self.check_health()?;
        let prior = verified.prior();
        let project = prior.project();
        let domain = prior.domain();
        let mut tx = self.db.begin_write().map_err(storage)?;
        tx.set_durability(redb::Durability::Immediate)
            .map_err(storage)?;
        tx.set_two_phase_commit(true);
        {
            let table = tx.open_table(PENDING).map_err(storage)?;
            let value = table
                .get(project.as_bytes().as_slice())
                .map_err(storage)?
                .ok_or(Error::Conflict)?;
            let pending = decode_pending(project, value.value())?;
            if pending.id != id
                || !pending.targets.iter().any(|target| {
                    target.project == project
                        && target.domain == domain
                        && target.root == prior.root()
                })
            {
                return Err(Error::Conflict);
            }
        }
        {
            let mut pins = tx.open_table(PINS).map_err(storage)?;
            let current = load_pin(&pins, project, domain)?;
            if current == *verified.next() {
                return Ok(current);
            }
            compare_pin(&pins, prior)?;
            save_pin(&mut pins, verified.next())?;
        }
        bump(&tx)?;
        self.commit(tx, vec![witness::RowKey::Pin(project, domain)])?;
        Ok(verified.next().clone())
    }

    pub fn pending(&self, project: ProjectId) -> Result<Option<PendingIntent>> {
        self.check_health()?;
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(PENDING).map_err(storage)?;
        table
            .get(project.as_bytes().as_slice())
            .map_err(storage)?
            .map(|bytes| decode_pending(project, bytes.value()))
            .transpose()
    }
    pub fn receipt(&self, id: ContentId) -> Result<Option<CompletionReceipt>> {
        self.check_health()?;
        let tx = self.db.begin_read().map_err(storage)?;
        read_receipt(&tx.open_table(RECEIPTS).map_err(storage)?, id)
    }
    pub fn status(&self) -> Result<StoreStatus> {
        self.check_health()?;
        let tx = self.db.begin_read().map_err(storage)?;
        let mut pins = Vec::new();
        for entry in tx
            .open_table(PINS)
            .map_err(storage)?
            .iter()
            .map_err(storage)?
        {
            let (key, value) = entry.map_err(storage)?;
            pins.push(decode_pin(key.value(), value.value())?.record().clone());
        }
        let mut pending = Vec::new();
        for entry in tx
            .open_table(PENDING)
            .map_err(storage)?
            .iter()
            .map_err(storage)?
        {
            let (key, value) = entry.map_err(storage)?;
            let project = ProjectId::from_bytes(
                key.value()
                    .try_into()
                    .map_err(|_| Error::Integrity("invalid pending key"))?,
            );
            pending.push(decode_pending(project, value.value())?);
        }
        Ok(StoreStatus {
            generation: read_generation(&tx.open_table(META).map_err(storage)?)?,
            pins,
            pending,
        })
    }
    /// Coordinator-only receipt creation after verifying exact native history.
    /// No repository mutation is retried here and a pending project is blocked.
    pub(crate) fn record_existing(
        &self,
        operation: PendingPolicyOperation,
        observed: &[VerifiedCheckpointAdvance],
        operation_targets: &[TrustPinRecord],
    ) -> Result<CompletionReceipt> {
        self.check_health()?;
        let id = operation.id()?;
        let project = operation.project();
        let expected = operation.targets()?;
        if observed.len() > MAX_OPERATION_DOMAINS || expected.len() != operation_targets.len() {
            return Err(Error::Invalid("existing operation checkpoint set mismatch"));
        }
        let observed = advance_map(observed, project)?;
        let mut targets = BTreeMap::new();
        for target in operation_targets {
            let expected = expected
                .get(&target.domain)
                .ok_or(Error::Invalid("foreign operation target"))?;
            let latest = observed
                .get(&target.domain)
                .ok_or(Error::Invalid("missing observed operation domain"))?
                .next();
            if target.project != project
                || target.root != latest.root()
                || target.checkpoint.head != expected.head
                || Some(target.checkpoint.sequence) != expected.sequence
                || expected.root.is_some_and(|root| root != target.root)
                || latest.checkpoint().sequence < target.checkpoint.sequence
                || targets.insert(target.domain, target.clone()).is_some()
            {
                return Err(Error::Invalid("existing operation target mismatch"));
            }
            TrustPin::restore_trusted_local_record(target.clone())?;
        }
        let mut tx = self.db.begin_write().map_err(storage)?;
        tx.set_durability(redb::Durability::Immediate)
            .map_err(storage)?;
        tx.set_two_phase_commit(true);
        require_no_pending(&tx, project)?;
        let existing = read_receipt(&tx.open_table(RECEIPTS).map_err(storage)?, id)?;
        if existing.is_none() {
            require_receipt_capacity(&tx)?;
        }
        let receipt = if let Some(receipt) = existing {
            if receipt.project != project
                || receipt.operation_targets != targets.values().cloned().collect::<Vec<_>>()
            {
                return Err(Error::Conflict);
            }
            receipt
        } else {
            CompletionReceipt {
                id,
                project,
                operation_targets: targets.values().cloned().collect(),
                targets: targets
                    .keys()
                    .map(|domain| observed[domain].next().record().clone())
                    .collect(),
                local_durable_host_trust: true,
            }
        };
        let mut changed = false;
        {
            let mut pins = tx.open_table(PINS).map_err(storage)?;
            for advance in observed.values() {
                compare_pin(&pins, advance.prior())?;
            }
            for advance in observed.values() {
                if advance.prior() != advance.next() {
                    save_pin(&mut pins, advance.next())?;
                    changed = true;
                }
            }
        }
        {
            let mut receipts = tx.open_table(RECEIPTS).map_err(storage)?;
            if receipts
                .get(id.as_bytes().as_slice())
                .map_err(storage)?
                .is_none()
            {
                if receipts.len().map_err(storage)? >= receipt_limit() {
                    return Err(Error::Limit);
                }
                let bytes = encode(&receipt, MAX_PENDING_BYTES)?;
                receipts
                    .insert(id.as_bytes().as_slice(), bytes.as_slice())
                    .map_err(storage)?;
                changed = true;
            }
        }
        if changed {
            bump(&tx)?;
            let mut keys: Vec<_> = observed
                .keys()
                .map(|domain| witness::RowKey::Pin(project, *domain))
                .collect();
            keys.push(witness::RowKey::Receipt(id));
            self.commit(tx, keys)?;
        }
        Ok(receipt)
    }
    pub fn stage(
        &self,
        operation: PendingPolicyOperation,
        observed: &[VerifiedCheckpointAdvance],
        projected: &[VerifiedCheckpointAdvance],
    ) -> Result<PendingIntent> {
        self.check_health()?;
        let id = operation.id()?;
        let project = operation.project();
        let operation_targets = operation.targets()?;
        if observed.len() > MAX_OPERATION_DOMAINS || projected.len() != operation_targets.len() {
            return Err(Error::Invalid("operation checkpoint set mismatch"));
        }
        let observed = advance_map(observed, project)?;
        let projected = advance_map(projected, project)?;
        if projected.keys().ne(operation_targets.keys()) {
            return Err(Error::Invalid("operation domains mismatch"));
        }
        for (domain, advance) in &projected {
            let target = &operation_targets[domain];
            let base = observed
                .get(domain)
                .ok_or(Error::Invalid("missing observed domain"))?
                .next();
            if advance.prior() != base
                || advance.next().checkpoint().head != target.head
                || target.sequence != Some(advance.next().checkpoint().sequence)
                || base.checkpoint().head != target.previous
                || target.root.is_some_and(|root| root != base.root())
            {
                return Err(Error::Invalid("projected operation checkpoint mismatch"));
            }
        }
        let intent = PendingIntent {
            id,
            operation,
            targets: projected
                .values()
                .map(|advance| advance.next().record().clone())
                .collect(),
        };
        let bytes = encode(&intent, MAX_PENDING_BYTES)?;
        let mut tx = self.db.begin_write().map_err(storage)?;
        tx.set_durability(redb::Durability::Immediate)
            .map_err(storage)?;
        tx.set_two_phase_commit(true);
        {
            let pending = tx.open_table(PENDING).map_err(storage)?;
            if let Some(existing) = pending
                .get(project.as_bytes().as_slice())
                .map_err(storage)?
            {
                let existing = decode_pending(project, existing.value())?;
                if existing == intent {
                    return Ok(existing);
                }
                return Err(Error::Pending);
            }
        }
        if read_receipt(&tx.open_table(RECEIPTS).map_err(storage)?, id)?.is_some() {
            return Err(Error::Conflict);
        }
        require_receipt_capacity(&tx)?;
        {
            let mut pins = tx.open_table(PINS).map_err(storage)?;
            for advance in observed.values() {
                compare_pin(&pins, advance.prior())?;
            }
            for advance in observed.values() {
                save_pin(&mut pins, advance.next())?;
            }
        }
        tx.open_table(PENDING)
            .map_err(storage)?
            .insert(project.as_bytes().as_slice(), bytes.as_slice())
            .map_err(storage)?;
        bump(&tx)?;
        let mut keys: Vec<_> = observed
            .keys()
            .map(|domain| witness::RowKey::Pin(project, *domain))
            .collect();
        keys.push(witness::RowKey::Pending(project));
        self.commit(tx, keys)?;
        Ok(intent)
    }
    pub fn finalize(
        &self,
        id: ContentId,
        actual: &[VerifiedCheckpointAdvance],
    ) -> Result<CompletionReceipt> {
        self.check_health()?;
        if actual.is_empty() || actual.len() > MAX_OPERATION_DOMAINS {
            return Err(Error::Limit);
        }
        let project = actual[0].prior().project();
        let actual = advance_map(actual, project)?;
        let mut tx = self.db.begin_write().map_err(storage)?;
        tx.set_durability(redb::Durability::Immediate)
            .map_err(storage)?;
        tx.set_two_phase_commit(true);
        let pending = {
            let table = tx.open_table(PENDING).map_err(storage)?;
            table
                .get(project.as_bytes().as_slice())
                .map_err(storage)?
                .map(|value| decode_pending(project, value.value()))
                .transpose()?
        };
        let Some(pending) = pending else {
            let receipt = read_receipt(&tx.open_table(RECEIPTS).map_err(storage)?, id)?
                .ok_or(Error::Conflict)?;
            if receipt.project != project || receipt.targets.len() != actual.len() {
                return Err(Error::Conflict);
            }
            let pins = tx.open_table(PINS).map_err(storage)?;
            for target in &receipt.operation_targets {
                let advance = actual.get(&target.domain).ok_or(Error::Conflict)?;
                if advance.prior().record() != target
                    || load_pin(&pins, project, target.domain)? != *advance.next()
                {
                    return Err(Error::Conflict);
                }
            }
            return Ok(receipt);
        };
        if pending.id != id || pending.targets.len() != actual.len() {
            return Err(Error::Conflict);
        }
        for target in &pending.targets {
            let advance = actual.get(&target.domain).ok_or(Error::Conflict)?;
            if advance.prior().record() != target {
                return Err(Error::Conflict);
            }
        }
        let mut operation_targets = pending.operation.targets()?;
        {
            let mut pins = tx.open_table(PINS).map_err(storage)?;
            // Floors were durably observed at staging. Project barrier forbids
            // unrelated advancement until this exact operation is recovered.
            for advance in actual.values() {
                let current = load_pin(&pins, project, advance.prior().domain())?;
                let target = operation_targets
                    .remove(&advance.prior().domain())
                    .ok_or(Error::Conflict)?;
                let expected_sequence = match &pending.operation {
                    PendingPolicyOperation::RegisterAuthority { .. } => 0,
                    _ => advance
                        .prior()
                        .checkpoint()
                        .sequence
                        .checked_sub(1)
                        .ok_or(Error::Conflict)?,
                };
                let staged_base = current.checkpoint().head == target.previous
                    && current.checkpoint().sequence == expected_sequence;
                // Independently learned recovery observations may already be
                // at the exact target or actual verified extension. The opaque
                // advance proves target -> actual, so a competing floor cannot
                // enter either exception and the pending inputs remain intact.
                if current.root() != advance.prior().root()
                    || !(staged_base || current == *advance.prior() || current == *advance.next())
                {
                    return Err(Error::Conflict);
                }
                save_pin(&mut pins, advance.next())?;
            }
        }
        let receipt = CompletionReceipt {
            id,
            project,
            operation_targets: pending.targets.clone(),
            targets: actual
                .values()
                .map(|advance| advance.next().record().clone())
                .collect(),
            local_durable_host_trust: true,
        };
        let bytes = encode(&receipt, MAX_PENDING_BYTES)?;
        {
            let mut receipts = tx.open_table(RECEIPTS).map_err(storage)?;
            if receipts.len().map_err(storage)? >= receipt_limit() {
                return Err(Error::Limit);
            }
            receipts
                .insert(id.as_bytes().as_slice(), bytes.as_slice())
                .map_err(storage)?;
        }
        tx.open_table(PENDING)
            .map_err(storage)?
            .remove(project.as_bytes().as_slice())
            .map_err(storage)?;
        bump(&tx)?;
        let mut keys: Vec<_> = actual
            .keys()
            .map(|domain| witness::RowKey::Pin(project, *domain))
            .collect();
        keys.extend([
            witness::RowKey::Pending(project),
            witness::RowKey::Receipt(id),
        ]);
        self.commit(tx, keys)?;
        Ok(receipt)
    }
}

fn receipt_limit() -> u64 {
    #[cfg(test)]
    if let Some(limit) = TEST_RECEIPT_LIMIT.get() {
        return limit;
    }
    MAX_RECEIPTS
}
#[cfg(test)]
thread_local! {static TEST_RECEIPT_LIMIT:std::cell::Cell<Option<u64>>=const{std::cell::Cell::new(None)};}
fn require_receipt_capacity(tx: &redb::WriteTransaction) -> Result<()> {
    let retained = tx
        .open_table(RECEIPTS)
        .map_err(storage)?
        .len()
        .map_err(storage)?;
    let reserved = tx
        .open_table(PENDING)
        .map_err(storage)?
        .len()
        .map_err(storage)?;
    if retained
        .checked_add(reserved)
        .is_none_or(|count| count >= receipt_limit())
    {
        Err(Error::Limit)
    } else {
        Ok(())
    }
}

fn check_control(record: &SignedControlRecord, project: ProjectId, domain: DomainId) -> Result<()> {
    if record.record.project != project || record.record.domain != domain {
        return Err(Error::Invalid("control context mismatch"));
    }
    record.record.canonical_bytes().map_err(policy)?;
    if serde_json::to_vec(record).map_err(storage)?.len() > 4_096 {
        return Err(Error::Limit);
    }
    Ok(())
}
fn advance_map(
    advances: &[VerifiedCheckpointAdvance],
    project: ProjectId,
) -> Result<BTreeMap<DomainId, &VerifiedCheckpointAdvance>> {
    let mut result = BTreeMap::new();
    for advance in advances {
        if advance.prior().project() != project
            || advance.next().project() != project
            || result.insert(advance.prior().domain(), advance).is_some()
        {
            return Err(Error::Invalid("duplicate or foreign checkpoint"));
        }
    }
    Ok(result)
}
fn pin_key(project: ProjectId, domain: DomainId) -> [u8; 32] {
    let mut key = [0; 32];
    key[..16].copy_from_slice(project.as_bytes());
    key[16..].copy_from_slice(domain.as_bytes());
    key
}
fn decode_pin(key: &[u8], bytes: &[u8]) -> Result<TrustPin> {
    let record = TrustPinRecord::decode(bytes)?;
    if key != pin_key(record.project, record.domain) {
        return Err(Error::Integrity("pin key mismatch"));
    }
    Ok(TrustPin::restore_trusted_local_record(record)?)
}
fn load_pin(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    project: ProjectId,
    domain: DomainId,
) -> Result<TrustPin> {
    let key = pin_key(project, domain);
    let bytes = table
        .get(key.as_slice())
        .map_err(storage)?
        .ok_or(Error::Unpinned)?;
    decode_pin(&key, bytes.value())
}
fn compare_pin(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    pin: &TrustPin,
) -> Result<()> {
    if load_pin(table, pin.project(), pin.domain())? != *pin {
        Err(Error::Conflict)
    } else {
        Ok(())
    }
}
fn save_pin(table: &mut redb::Table<&[u8], &[u8]>, pin: &TrustPin) -> Result<()> {
    let bytes = pin.record().canonical_bytes()?;
    table
        .insert(
            pin_key(pin.project(), pin.domain()).as_slice(),
            bytes.as_slice(),
        )
        .map_err(storage)?;
    Ok(())
}
fn require_no_pending(tx: &redb::WriteTransaction, project: ProjectId) -> Result<()> {
    if tx
        .open_table(PENDING)
        .map_err(storage)?
        .get(project.as_bytes().as_slice())
        .map_err(storage)?
        .is_some()
    {
        Err(Error::Pending)
    } else {
        Ok(())
    }
}
fn read_generation(table: &impl ReadableTable<&'static str, &'static [u8]>) -> Result<u64> {
    let bytes = table
        .get("generation")
        .map_err(storage)?
        .ok_or(Error::Integrity("missing generation"))?;
    Ok(u64::from_be_bytes(
        bytes
            .value()
            .try_into()
            .map_err(|_| Error::Integrity("invalid generation"))?,
    ))
}
fn bump(tx: &redb::WriteTransaction) -> Result<()> {
    let mut meta = tx.open_table(META).map_err(storage)?;
    let next = read_generation(&meta)?.checked_add(1).ok_or(Error::Limit)?;
    meta.insert("generation", next.to_be_bytes().as_slice())
        .map_err(storage)?;
    Ok(())
}
fn decode_pending(project: ProjectId, bytes: &[u8]) -> Result<PendingIntent> {
    let intent: PendingIntent = decode(bytes, MAX_PENDING_BYTES)?;
    if intent.operation.project() != project
        || intent.id != intent.operation.id()?
        || intent.targets.is_empty()
        || intent.targets.len() > MAX_OPERATION_DOMAINS
    {
        return Err(Error::Integrity("invalid pending intent"));
    }
    let targets = intent.operation.targets()?;
    if targets.len() != intent.targets.len() {
        return Err(Error::Integrity("pending targets mismatch"));
    }
    let mut seen = BTreeSet::new();
    for pin in &intent.targets {
        let target = targets
            .get(&pin.domain)
            .ok_or(Error::Integrity("pending domain mismatch"))?;
        if pin.project != project
            || pin.checkpoint.head != target.head
            || Some(pin.checkpoint.sequence) != target.sequence
            || !seen.insert(pin.domain)
            || target.root.is_some_and(|root| root != pin.root)
        {
            return Err(Error::Integrity("invalid pending checkpoint"));
        }
        TrustPin::restore_trusted_local_record(pin.clone())?;
    }
    Ok(intent)
}
fn read_receipt(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    id: ContentId,
) -> Result<Option<CompletionReceipt>> {
    table
        .get(id.as_bytes().as_slice())
        .map_err(storage)?
        .map(|value| {
            let receipt = decode(value.value(), MAX_PENDING_BYTES)?;
            validate_receipt(id, &receipt)?;
            Ok(receipt)
        })
        .transpose()
}
fn validate_receipt(id: ContentId, receipt: &CompletionReceipt) -> Result<()> {
    if receipt.id != id
        || !receipt.local_durable_host_trust
        || receipt.targets.is_empty()
        || receipt.targets.len() > MAX_OPERATION_DOMAINS
        || receipt.operation_targets.len() != receipt.targets.len()
    {
        return Err(Error::Integrity("invalid completion receipt"));
    }
    let mut domains = BTreeSet::new();
    for pin in &receipt.targets {
        if pin.project != receipt.project || !domains.insert(pin.domain) {
            return Err(Error::Integrity("receipt context mismatch"));
        }
        TrustPin::restore_trusted_local_record(pin.clone())?;
    }
    let mut operation_domains = BTreeSet::new();
    for pin in &receipt.operation_targets {
        if pin.project != receipt.project || !operation_domains.insert(pin.domain) {
            return Err(Error::Integrity("receipt operation context mismatch"));
        }
        let completion = receipt
            .targets
            .iter()
            .find(|target| target.domain == pin.domain)
            .ok_or(Error::Integrity("receipt operation domain mismatch"))?;
        if completion.root != pin.root || completion.checkpoint.sequence < pin.checkpoint.sequence {
            return Err(Error::Integrity("receipt completion precedes operation"));
        }
        TrustPin::restore_trusted_local_record(pin.clone())?;
    }
    Ok(())
}
fn encode<T: Serialize>(value: &T, max: usize) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value).map_err(storage)?;
    if bytes.len() > max {
        Err(Error::Limit)
    } else {
        Ok(bytes)
    }
}
fn decode<T: DeserializeOwned + Serialize>(bytes: &[u8], max: usize) -> Result<T> {
    if bytes.len() > max {
        return Err(Error::Limit);
    }
    let value: T =
        serde_json::from_slice(bytes).map_err(|_| Error::Integrity("invalid canonical JSON"))?;
    if encode(&value, max)? != bytes {
        return Err(Error::Integrity("noncanonical JSON"));
    }
    Ok(value)
}
fn storage(error: impl std::fmt::Display) -> Error {
    Error::Storage(error.to_string())
}
fn database(error: redb::DatabaseError) -> Error {
    match error {
        redb::DatabaseError::DatabaseAlreadyOpen => Error::Busy,
        other => storage(other),
    }
}
fn policy(_: bimv_core::identity::policy::PolicyError) -> Error {
    Error::Invalid("invalid signed control record")
}
mod anchor_json {
    use super::*;
    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Record {
        project: ProjectId,
        domain: DomainId,
        root: PublicKey,
    }
    pub fn serialize<S: serde::Serializer>(
        anchor: &TrustAnchor,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        Record {
            project: anchor.project(),
            domain: anchor.domain(),
            root: *anchor.root(),
        }
        .serialize(serializer)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<TrustAnchor, D::Error> {
        let record = Record::deserialize(deserializer)?;
        Ok(TrustAnchor::new(record.project, record.domain, record.root))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bimv_core::{
        UserId,
        identity::{
            crypto::{MemorySigner, Signer},
            policy::{Permission, PolicyState, Subject},
            trust::TRUST_PROFILE,
        },
    };
    use std::fs;
    fn private_tempdir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        }
        dir
    }
    struct Fixture {
        _dir: tempfile::TempDir,
        store: TrustStore,
        root: MemorySigner,
        pin: TrustPin,
        policy: PolicyState,
    }
    impl Fixture {
        fn new() -> Self {
            let dir = private_tempdir();
            let store = TrustStore::create_new(dir.path().join("account-trust")).unwrap();
            let root = MemorySigner::from_seed([97; 32]);
            let enrollment = TrustEnrollment {
                profile: TRUST_PROFILE,
                project: ProjectId::from_bytes([1; 16]),
                domain: DomainId::from_bytes([2; 16]),
                root: root.public_key(),
            };
            let pin = store
                .bootstrap(
                    &enrollment,
                    enrollment.fingerprint(),
                    enrollment.digest().unwrap(),
                )
                .unwrap();
            let policy = PolicyState::new(pin.anchor());
            Self {
                _dir: dir,
                store,
                root,
                pin,
                policy,
            }
        }
        fn control(&mut self) -> SignedControlRecord {
            let key = MemorySigner::from_seed([45; 32]).public_key();
            let change = ControlChange::Enroll {
                subject: Subject::User(UserId::from_bytes([3; 16])),
                public_key: key,
                permissions: vec![Permission::Edit],
            };
            let digest = self
                .policy
                .prepare_control(change.clone(), self.root.public_key().credential_id())
                .digest()
                .unwrap();
            self.policy
                .create_control(change, &mut self.root, digest)
                .unwrap()
        }
        fn staged(&mut self) -> (PendingIntent, VerifiedCheckpointAdvance) {
            let record = self.control();
            let operation = PendingPolicyOperation::AppendControl {
                anchor: self.pin.anchor(),
                remembered: Some(self.pin.checkpoint().head),
                expected_policy: self.policy.head(),
                record: record.clone(),
            };
            let observed = self.pin.advance_verified_policy(&self.policy).unwrap();
            self.policy.apply(record).unwrap();
            let projected = observed
                .next()
                .advance_verified_policy(&self.policy)
                .unwrap();
            let pending = self
                .store
                .stage(
                    operation,
                    std::slice::from_ref(&observed),
                    std::slice::from_ref(&projected),
                )
                .unwrap();
            (pending, projected)
        }
    }
    #[test]
    fn create_open_are_distinct_and_missing_never_recreated() {
        let dir = private_tempdir();
        let path = dir.path().join("trust");
        assert!(TrustStore::open_existing(&path).is_err());
        assert!(!path.exists());
        let store = TrustStore::create_new(&path).unwrap();
        assert!(TrustStore::create_new(&path).is_err());
        fs::remove_file(path.join(FILE_NAME)).unwrap();
        assert!(store.guard().is_err());
        assert!(!path.join(FILE_NAME).exists());
    }
    #[test]
    fn explicit_bootstrap_rejects_wrong_confirmation_and_root_substitution() {
        let f = Fixture::new();
        let enrollment = TrustEnrollment {
            profile: TRUST_PROFILE,
            project: f.pin.project(),
            domain: f.pin.domain(),
            root: MemorySigner::from_seed([99; 32]).public_key(),
        };
        assert!(
            f.store
                .bootstrap(
                    &enrollment,
                    enrollment.fingerprint(),
                    ContentId::from_bytes([0; 32])
                )
                .is_err()
        );
        assert!(matches!(
            f.store.bootstrap(
                &enrollment,
                enrollment.fingerprint(),
                enrollment.digest().unwrap()
            ),
            Err(Error::Conflict)
        ));
        assert_eq!(f.store.pin(f.pin.project(), f.pin.domain()).unwrap(), f.pin);
    }
    #[test]
    fn guard_is_exclusive_short_and_reopenable() {
        let f = Fixture::new();
        let guard = f.store.guard().unwrap();
        assert!(matches!(f.store.guard(), Err(Error::Busy)));
        drop(guard);
        assert!(f.store.guard().is_ok());
    }
    #[test]
    fn verified_floor_is_monotonic_and_exact_next_retry_is_idempotent() {
        let mut f = Fixture::new();
        let control = f.control();
        f.policy.apply(control).unwrap();
        let advance = f.pin.advance_verified_policy(&f.policy).unwrap();
        assert_eq!(f.store.advance(&advance).unwrap(), *advance.next());
        let generation = f.store.guard().unwrap().generation().unwrap();
        assert_eq!(f.store.advance(&advance).unwrap(), *advance.next());
        assert_eq!(f.store.guard().unwrap().generation().unwrap(), generation);
        let no_change = f
            .pin
            .advance_verified_policy(&PolicyState::new(f.pin.anchor()))
            .unwrap();
        assert!(matches!(f.store.advance(&no_change), Err(Error::Conflict)));
        assert_eq!(
            TrustStore::open_existing(f.store.path())
                .unwrap()
                .pin(f.pin.project(), f.pin.domain())
                .unwrap(),
            *advance.next()
        );
    }
    #[test]
    fn pending_survives_reopen_and_blocks_entire_project_until_verified_actual() {
        let mut f = Fixture::new();
        let (pending, projected) = f.staged();
        let store = TrustStore::open_existing(f.store.path()).unwrap();
        assert_eq!(
            store.pending(f.pin.project()).unwrap(),
            Some(pending.clone())
        );
        assert!(matches!(
            store.pin(f.pin.project(), f.pin.domain()),
            Err(Error::Pending)
        ));
        assert!(matches!(store.pins(f.pin.project()), Err(Error::Pending)));
        assert!(matches!(store.advance(&projected), Err(Error::Pending)));
        let actual = projected.next().advance_verified_policy(&f.policy).unwrap();
        let receipt = store
            .finalize(pending.id, std::slice::from_ref(&actual))
            .unwrap();
        assert!(receipt.local_durable_host_trust);
        assert_eq!(
            store.pin(f.pin.project(), f.pin.domain()).unwrap(),
            *actual.next()
        );
        assert!(store.pending(f.pin.project()).unwrap().is_none());
        assert_eq!(
            store
                .finalize(pending.id, std::slice::from_ref(&actual))
                .unwrap(),
            receipt
        );
        assert_eq!(store.receipt(pending.id).unwrap(), Some(receipt));
    }
    #[test]
    fn old_repository_cannot_cancel_pending() {
        let mut f = Fixture::new();
        let (pending, _) = f.staged();
        let old = f
            .pin
            .advance_verified_policy(&PolicyState::new(f.pin.anchor()))
            .unwrap();
        assert!(f.store.finalize(pending.id, &[old]).is_err());
        assert_eq!(f.store.pending(f.pin.project()).unwrap(), Some(pending));
    }
    #[test]
    fn exact_pending_restage_is_read_only_but_other_operations_block() {
        let mut f = Fixture::new();
        let before = f.pin.advance_verified_policy(&f.policy).unwrap();
        let (pending, projected) = f.staged();
        let generation = f.store.guard().unwrap().generation().unwrap();
        assert_eq!(
            f.store
                .stage(
                    pending.operation.clone(),
                    std::slice::from_ref(&before),
                    std::slice::from_ref(&projected)
                )
                .unwrap(),
            pending
        );
        assert_eq!(f.store.guard().unwrap().generation().unwrap(), generation);
        let mut changed = pending.operation.clone();
        if let PendingPolicyOperation::AppendControl { remembered, .. } = &mut changed {
            *remembered = None;
        }
        assert!(matches!(
            f.store.stage(changed, &[before], &[projected]),
            Err(Error::Pending)
        ));
    }
    #[test]
    fn finalize_rejects_forged_equal_sequence_base_without_clearing_barrier() {
        let mut f = Fixture::new();
        let (pending, projected) = f.staged();
        let guard = f.store.guard().unwrap();
        let tx = guard.db.begin_write().unwrap();
        {
            let mut table = tx.open_table(PINS).unwrap();
            let mut record = f.pin.record().clone();
            record.checkpoint.head = ContentId::from_bytes([81; 32]);
            record.checkpoint.sequence = 1;
            let bytes = record.canonical_bytes().unwrap();
            table
                .insert(
                    pin_key(record.project, record.domain).as_slice(),
                    bytes.as_slice(),
                )
                .unwrap();
        }
        tx.commit().unwrap();
        let actual = projected.next().advance_verified_policy(&f.policy).unwrap();
        assert!(guard.finalize(pending.id, &[actual]).is_err());
        assert_eq!(guard.pending(f.pin.project()).unwrap(), Some(pending));
    }
    #[test]
    fn completed_finalize_rejects_foreign_project_evidence() {
        let mut f = Fixture::new();
        let (pending, projected) = f.staged();
        let actual = projected.next().advance_verified_policy(&f.policy).unwrap();
        f.store.finalize(pending.id, &[actual]).unwrap();
        let enrollment = TrustEnrollment {
            profile: TRUST_PROFILE,
            project: ProjectId::from_bytes([88; 16]),
            domain: f.pin.domain(),
            root: f.root.public_key(),
        };
        let foreign = enrollment
            .confirm(enrollment.fingerprint(), enrollment.digest().unwrap())
            .unwrap();
        let foreign = foreign
            .advance_verified_policy(&PolicyState::new(foreign.anchor()))
            .unwrap();
        assert!(matches!(
            f.store.finalize(pending.id, &[foreign]),
            Err(Error::Conflict)
        ));
    }
    #[test]
    fn unknown_tables_and_noncanonical_rows_fail_closed() {
        let f = Fixture::new();
        let guard = f.store.guard().unwrap();
        let tx = guard.db.begin_write().unwrap();
        tx.open_multimap_table(redb::MultimapTableDefinition::<&[u8], &[u8]>::new("extra"))
            .unwrap();
        tx.commit().unwrap();
        drop(guard);
        assert!(matches!(f.store.guard(), Err(Error::Integrity(_))));
    }
    #[test]
    fn staged_targets_must_match_exact_signed_operation_atomically() {
        let mut f = Fixture::new();
        let record = f.control();
        let observed = f.pin.advance_verified_policy(&f.policy).unwrap();
        let operation = PendingPolicyOperation::AppendControl {
            anchor: f.pin.anchor(),
            remembered: None,
            expected_policy: f.policy.head(),
            record,
        };
        let generation = f.store.guard().unwrap().generation().unwrap();
        assert!(
            f.store
                .stage(
                    operation,
                    std::slice::from_ref(&observed),
                    std::slice::from_ref(&observed)
                )
                .is_err()
        );
        assert_eq!(f.store.guard().unwrap().generation().unwrap(), generation);
        assert!(f.store.pending(f.pin.project()).unwrap().is_none());
    }
    #[cfg(unix)]
    #[test]
    fn unix_modes_symlinks_hardlinks_and_writable_ancestor_rejected() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let f = Fixture::new();
        let db = f.store.path().join(FILE_NAME);
        fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(f.store.guard().is_err());
        fs::set_permissions(&db, fs::Permissions::from_mode(0o600)).unwrap();
        let link = f._dir.path().join("db-link");
        fs::hard_link(&db, &link).unwrap();
        assert!(f.store.guard().is_err());
        fs::remove_file(link).unwrap();
        let alias = f._dir.path().join("alias");
        symlink(f.store.path(), &alias).unwrap();
        assert!(TrustStore::open_existing(&alias).is_err());
        fs::set_permissions(f._dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(f.store.guard().is_err());
        fs::set_permissions(f._dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(f.store.guard().is_ok());
    }
    #[test]
    fn bounded_canonical_operation_decode_rejects_unknown_and_oversized_data() {
        let mut f = Fixture::new();
        let record = f.control();
        let operation = PendingPolicyOperation::AppendControl {
            anchor: f.pin.anchor(),
            remembered: None,
            expected_policy: f.policy.head(),
            record,
        };
        let bytes = operation.canonical_bytes().unwrap();
        assert_eq!(PendingPolicyOperation::decode(&bytes).unwrap(), operation);
        let mut whitespace = bytes.clone();
        whitespace.push(b' ');
        assert!(PendingPolicyOperation::decode(&whitespace).is_err());
        assert!(PendingPolicyOperation::decode(&vec![0; MAX_OPERATION_BYTES + 1]).is_err());
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        value["AppendControl"]["extra"] = serde_json::json!(true);
        assert!(PendingPolicyOperation::decode(&serde_json::to_vec(&value).unwrap()).is_err());
    }
    #[test]
    fn completion_retry_preserves_first_receipt_when_actual_chain_extends_target() {
        let mut f = Fixture::new();
        let (pending, projected) = f.staged();
        let credential = MemorySigner::from_seed([45; 32])
            .public_key()
            .credential_id();
        let change = ControlChange::SetPermissions {
            credential,
            permissions: vec![Permission::Edit, Permission::Comment],
        };
        let digest = f
            .policy
            .prepare_control(change.clone(), f.root.public_key().credential_id())
            .digest()
            .unwrap();
        let record = f
            .policy
            .create_control(change, &mut f.root, digest)
            .unwrap();
        f.policy.apply(record).unwrap();
        let actual = projected.next().advance_verified_policy(&f.policy).unwrap();
        let receipt = f
            .store
            .finalize(pending.id, std::slice::from_ref(&actual))
            .unwrap();
        assert_ne!(receipt.operation_targets, receipt.targets);
        assert_eq!(
            f.store
                .finalize(pending.id, std::slice::from_ref(&actual))
                .unwrap(),
            receipt
        );
        let change = ControlChange::SetPermissions {
            credential,
            permissions: vec![Permission::Edit],
        };
        let digest = f
            .policy
            .prepare_control(change.clone(), f.root.public_key().credential_id())
            .digest()
            .unwrap();
        let record = f
            .policy
            .create_control(change, &mut f.root, digest)
            .unwrap();
        f.policy.apply(record).unwrap();
        let current = f.store.pin(f.pin.project(), f.pin.domain()).unwrap();
        f.store
            .advance(&current.advance_verified_policy(&f.policy).unwrap())
            .unwrap();
        let later = projected.next().advance_verified_policy(&f.policy).unwrap();
        assert_eq!(f.store.finalize(pending.id, &[later]).unwrap(), receipt);
    }
    #[test]
    fn existing_native_operation_receipt_observes_floors_without_model_retry() {
        let mut f = Fixture::new();
        let record = f.control();
        let operation = PendingPolicyOperation::AppendControl {
            anchor: f.pin.anchor(),
            remembered: None,
            expected_policy: f.policy.head(),
            record: record.clone(),
        };
        f.policy.apply(record).unwrap();
        let observed = f.pin.advance_verified_policy(&f.policy).unwrap();
        let guard = f.store.guard().unwrap();
        let receipt = guard
            .record_existing(
                operation.clone(),
                std::slice::from_ref(&observed),
                &[observed.next().record().clone()],
            )
            .unwrap();
        assert_eq!(receipt.targets[0], *observed.next().record());
        assert!(guard.pending(f.pin.project()).unwrap().is_none());
        let current = guard.pin(f.pin.project(), f.pin.domain()).unwrap();
        let same = current.advance_verified_policy(&f.policy).unwrap();
        let generation = guard.generation().unwrap();
        assert_eq!(
            guard
                .record_existing(operation, &[same], &receipt.operation_targets)
                .unwrap(),
            receipt
        );
        assert_eq!(guard.generation().unwrap(), generation);
    }
    #[test]
    fn pending_reserves_completion_capacity_against_other_projects() {
        struct Limit;
        impl Drop for Limit {
            fn drop(&mut self) {
                TEST_RECEIPT_LIMIT.set(None);
            }
        }
        TEST_RECEIPT_LIMIT.set(Some(1));
        let _limit = Limit;
        let mut f = Fixture::new();
        let (pending, projected) = f.staged();
        let enrollment = TrustEnrollment {
            profile: TRUST_PROFILE,
            project: ProjectId::from_bytes([29; 16]),
            domain: DomainId::from_bytes([9; 16]),
            root: f.root.public_key(),
        };
        let foreign = f
            .store
            .bootstrap(
                &enrollment,
                enrollment.fingerprint(),
                enrollment.digest().unwrap(),
            )
            .unwrap();
        let old = foreign
            .advance_verified_policy(&PolicyState::new(foreign.anchor()))
            .unwrap();
        let operation = PendingPolicyOperation::RegisterAuthority {
            anchor: foreign.anchor(),
            activation: None,
        };
        let generation = f.store.guard().unwrap().generation().unwrap();
        assert!(matches!(
            f.store.stage(
                operation.clone(),
                std::slice::from_ref(&old),
                std::slice::from_ref(&old)
            ),
            Err(Error::Limit)
        ));
        assert!(matches!(
            f.store.guard().unwrap().record_existing(
                operation,
                std::slice::from_ref(&old),
                &[old.next().record().clone()]
            ),
            Err(Error::Limit)
        ));
        assert_eq!(f.store.guard().unwrap().generation().unwrap(), generation);
        assert!(f.store.pending(foreign.project()).unwrap().is_none());
        let actual = projected.next().advance_verified_policy(&f.policy).unwrap();
        let receipt = f
            .store
            .finalize(pending.id, std::slice::from_ref(&actual))
            .unwrap();
        assert_eq!(f.store.finalize(pending.id, &[actual]).unwrap(), receipt);
        assert!(f.store.guard().is_ok());
    }
}

#[cfg(test)]
mod pending_learning_tests {
    use super::*;
    use bimv_core::{
        UserId,
        identity::{
            crypto::{MemorySigner, Signer},
            policy::{Permission, PolicyState, Subject},
            trust::TRUST_PROFILE,
        },
    };

    fn signed(
        policy: &PolicyState,
        root: &mut impl Signer,
        change: ControlChange,
    ) -> SignedControlRecord {
        let body = policy.prepare_control(change, root.public_key().credential_id());
        let confirmation = body.digest().unwrap();
        SignedControlRecord::sign_record(body, root, confirmation).unwrap()
    }
    struct Fixture {
        _directory: tempfile::TempDir,
        store: TrustStore,
        root: MemorySigner,
        pin: TrustPin,
        base: PolicyState,
        target: PolicyState,
        pending: PendingIntent,
        user: MemorySigner,
    }
    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                    .unwrap();
            }
            let store = TrustStore::create_new(directory.path().join("trust")).unwrap();
            let mut root = MemorySigner::from_seed([123; 32]);
            let enrollment = TrustEnrollment {
                profile: TRUST_PROFILE,
                project: ProjectId::from_bytes([121; 16]),
                domain: DomainId::from_bytes([122; 16]),
                root: root.public_key(),
            };
            let initial = store
                .bootstrap(
                    &enrollment,
                    enrollment.fingerprint(),
                    enrollment.digest().unwrap(),
                )
                .unwrap();
            let mut base = PolicyState::new(initial.anchor());
            let user = MemorySigner::from_seed([124; 32]);
            let record = signed(
                &base,
                &mut root,
                ControlChange::Enroll {
                    subject: Subject::User(UserId::from_bytes([125; 16])),
                    public_key: user.public_key(),
                    permissions: vec![Permission::Edit],
                },
            );
            base.apply(record).unwrap();
            let pin = store
                .advance(&initial.advance_verified_policy(&base).unwrap())
                .unwrap();
            let record = signed(
                &base,
                &mut root,
                ControlChange::SetPermissions {
                    credential: user.public_key().credential_id(),
                    permissions: vec![Permission::Comment],
                },
            );
            let operation = PendingPolicyOperation::AppendControl {
                anchor: pin.anchor(),
                remembered: Some(pin.checkpoint().head),
                expected_policy: base.head(),
                record: record.clone(),
            };
            let observed = pin.advance_verified_policy(&base).unwrap();
            let mut target = base.clone();
            target.apply(record).unwrap();
            let projected = pin.advance_verified_policy(&target).unwrap();
            let pending = store.stage(operation, &[observed], &[projected]).unwrap();
            Self {
                _directory: directory,
                store,
                root,
                pin,
                base,
                target,
                pending,
                user,
            }
        }
    }
    #[test]
    fn pending_learning_preserves_extension_and_finalizes_without_rewriting_inputs() {
        for learn_target_only in [false, true] {
            let mut f = Fixture::new();
            let mut latest = f.target.clone();
            let revoke = signed(
                &latest,
                &mut f.root,
                ControlChange::Revoke {
                    credential: f.user.public_key().credential_id(),
                },
            );
            latest.apply(revoke).unwrap();
            let observed = f
                .pin
                .advance_verified_policy(if learn_target_only {
                    &f.target
                } else {
                    &latest
                })
                .unwrap();
            let guard = f.store.guard().unwrap();
            let learned = guard
                .learn_pending_checkpoint(f.pending.id, &observed)
                .unwrap();
            assert_eq!(
                learned.checkpoint().head,
                if learn_target_only {
                    f.target.head()
                } else {
                    latest.head()
                }
            );
            assert_eq!(
                guard.pending(f.pin.project()).unwrap(),
                Some(f.pending.clone())
            );
            assert!(matches!(
                guard.pin(f.pin.project(), f.pin.domain()),
                Err(Error::Pending)
            ));
            let generation = guard.generation().unwrap();
            assert_eq!(
                guard
                    .learn_pending_checkpoint(f.pending.id, &observed)
                    .unwrap(),
                learned
            );
            assert_eq!(guard.generation().unwrap(), generation);
            drop(guard);
            let guard = f.store.guard().unwrap();
            assert_eq!(
                guard.recovery_pin(f.pin.project(), f.pin.domain()).unwrap(),
                learned
            );
            let target =
                TrustPin::restore_trusted_local_record(f.pending.targets[0].clone()).unwrap();
            let actual = target.advance_verified_policy(&latest).unwrap();
            let final_pin = actual.next().clone();
            let receipt = guard.finalize(f.pending.id, &[actual]).unwrap();
            assert_eq!(receipt.operation_targets, f.pending.targets);
            assert_eq!(receipt.targets, vec![final_pin.record().clone()]);
            assert!(guard.pending(f.pin.project()).unwrap().is_none());
            assert_eq!(
                guard.pin(f.pin.project(), f.pin.domain()).unwrap(),
                final_pin
            );
        }
    }
    #[test]
    fn pending_learning_competing_revocation_survives_reopen_and_blocks_older_recovery() {
        let mut f = Fixture::new();
        let mut competing = f.base.clone();
        let revoke = signed(
            &competing,
            &mut f.root,
            ControlChange::Revoke {
                credential: f.user.public_key().credential_id(),
            },
        );
        competing.apply(revoke).unwrap();
        let learned = f.pin.advance_verified_policy(&competing).unwrap();
        f.store
            .guard()
            .unwrap()
            .learn_pending_checkpoint(f.pending.id, &learned)
            .unwrap();
        let guard = f.store.guard().unwrap();
        let floor = guard.recovery_pin(f.pin.project(), f.pin.domain()).unwrap();
        assert_eq!(floor, *learned.next());
        assert!(floor.advance_verified_policy(&f.base).is_err());
        assert!(floor.advance_verified_policy(&f.target).is_err());
        let stale = f.pin.advance_verified_policy(&f.target).unwrap();
        assert!(matches!(
            guard.learn_pending_checkpoint(f.pending.id, &stale),
            Err(Error::Conflict)
        ));
        let target = TrustPin::restore_trusted_local_record(f.pending.targets[0].clone()).unwrap();
        let actual = target.advance_verified_policy(&f.target).unwrap();
        assert!(matches!(
            guard.finalize(f.pending.id, &[actual]),
            Err(Error::Conflict)
        ));
        assert_eq!(
            guard.pending(f.pin.project()).unwrap(),
            Some(f.pending.clone())
        );
        assert!(guard.receipt(f.pending.id).unwrap().is_none());
    }
    #[test]
    fn pending_learning_rejects_other_operation_and_domain_without_changing_floor() {
        let f = Fixture::new();
        let guard = f.store.guard().unwrap();
        let valid = f.pin.advance_verified_policy(&f.target).unwrap();
        let generation = guard.generation().unwrap();
        assert!(matches!(
            guard.learn_pending_checkpoint(ContentId::hash(b"wrong operation"), &valid),
            Err(Error::Conflict)
        ));
        let enrollment = TrustEnrollment {
            profile: TRUST_PROFILE,
            project: f.pin.project(),
            domain: DomainId::from_bytes([126; 16]),
            root: f.pin.root(),
        };
        let foreign = enrollment
            .confirm(enrollment.fingerprint(), enrollment.digest().unwrap())
            .unwrap();
        let proof = foreign
            .advance_verified_policy(&PolicyState::new(foreign.anchor()))
            .unwrap();
        assert!(matches!(
            guard.learn_pending_checkpoint(f.pending.id, &proof),
            Err(Error::Conflict)
        ));
        assert_eq!(guard.generation().unwrap(), generation);
        assert_eq!(
            guard.recovery_pin(f.pin.project(), f.pin.domain()).unwrap(),
            f.pin
        );
        assert_eq!(guard.pending(f.pin.project()).unwrap(), Some(f.pending));
    }
}
