// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Durable, immutable authority evidence and signed proposals.
//!
//! Retention never applies a model edit, moves a branch, or establishes shared
//! admission. Persisted roots are declarations: each write requires caller trust.
use crate::identity::{
    action::{SignedAction, check_admission, verify_action},
    dossier::PresentedPolicyDecision,
    policy::{MAX_CONTROL_RECORDS, PolicyState, SignedControlRecord, TrustAnchor},
    trust::{TrustPin, VerifiedCheckpointAdvance},
};
use crate::native_write::NativeWrite;
use crate::repository::META;
use crate::{ActionId, ContentId, DomainId, Error, PreparedPolicyWrite, Repository, Result};
use redb::{
    Durability, ReadTransaction, ReadableTable, ReadableTableMetadata, TableDefinition, TableHandle,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const ANCHORS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("authority_anchors");
pub(crate) const CONTROLS: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("authority_controls");
pub(crate) const ACTIONS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("authority_actions");
pub(crate) const MAX_CONTROL_JSON_BYTES: usize = 4096;
pub(crate) const MAX_ACTION_JSON_BYTES: usize = 65_536;
pub(crate) const MAX_RETAINED_ACTIONS: u64 = 1_000_000;
const MAX_AUTHORITIES: u64 = 1024;
const MAX_CACHED_AUTHORITIES: usize = 2;
pub const MAX_AUTHORITY_BATCH_ACTIONS: usize = 10_000;
pub const MAX_AUTHORITY_BATCH_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedAction {
    pub action: SignedAction,
    /// Policy actually verified when the proposal was first durably retained.
    pub retained_policy: ContentId,
}

#[derive(Clone, Debug, Serialize)]
pub struct RetainedActionReceipt {
    pub action: ActionId,
    pub signed_content: ContentId,
    pub retained_policy: ContentId,
    pub presented_policy: ContentId,
    pub presented_policy_decision: PresentedPolicyDecision,
    pub durability: &'static str,
    pub shared_admission: bool,
    pub content_closure_verified: bool,
    pub replayed: bool,
}

struct CachedAuthority {
    anchor: TrustAnchor,
    current: PolicyState,
    checkpoints: BTreeMap<ContentId, u64>,
    historical: Option<PolicyState>,
    lifecycle: bool,
}

/// Bounded, disposable verified snapshots. A transaction reads its actual
/// database head before reusing a snapshot. Failed writes never publish a cache
/// advance. There is no per-proposal clone of the complete control history.
#[derive(Default)]
pub(crate) struct AuthorityCache {
    entries: Vec<CachedAuthority>,
    #[cfg(test)]
    current_replays: usize,
    #[cfg(test)]
    control_applications: usize,
}
impl AuthorityCache {
    fn take(
        &mut self,
        anchor: &TrustAnchor,
        head: ContentId,
        lifecycle: bool,
    ) -> Option<CachedAuthority> {
        let index = self
            .entries
            .iter()
            .position(|entry| &entry.anchor == anchor)?;
        let entry = self.entries.swap_remove(index);
        (entry.current.head() == head && entry.lifecycle == lifecycle).then_some(entry)
    }
    fn store(&mut self, entry: CachedAuthority) {
        self.entries
            .retain(|old| old.anchor.domain() != entry.anchor.domain());
        if self.entries.len() == MAX_CACHED_AUTHORITIES {
            self.entries.remove(0);
        }
        self.entries.push(entry);
    }
}

fn invalid(error: impl std::fmt::Display) -> Error {
    Error::Invalid(error.to_string())
}
fn integrity(error: impl std::fmt::Display) -> Error {
    Error::Integrity(error.to_string())
}
fn canonical_json<T: Serialize>(value: &T, bound: usize) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value).map_err(invalid)?;
    if bytes.len() > bound {
        return Err(Error::Limit("authority record bytes"));
    }
    Ok(bytes)
}
fn decode_json<T: DeserializeOwned + Serialize>(bytes: &[u8], bound: usize) -> Result<T> {
    if bytes.len() > bound {
        return Err(Error::Limit("authority record bytes"));
    }
    let value: T = serde_json::from_slice(bytes).map_err(integrity)?;
    if serde_json::to_vec(&value).map_err(integrity)? != bytes {
        return Err(Error::Integrity(
            "noncanonical stored authority JSON".into(),
        ));
    }
    Ok(value)
}
pub(crate) fn decode_control(bytes: &[u8]) -> Result<SignedControlRecord> {
    decode_json(bytes, MAX_CONTROL_JSON_BYTES)
}
pub(crate) fn decode_retained(bytes: &[u8]) -> Result<RetainedAction> {
    decode_json(bytes, MAX_ACTION_JSON_BYTES)
}
fn control_key(domain: DomainId, sequence: u64) -> [u8; 24] {
    let mut key = [0; 24];
    key[..16].copy_from_slice(domain.as_bytes());
    key[16..].copy_from_slice(&sequence.to_be_bytes());
    key
}
fn action_key(domain: DomainId, action: ActionId) -> [u8; 32] {
    let mut key = [0; 32];
    key[..16].copy_from_slice(domain.as_bytes());
    key[16..].copy_from_slice(action.as_bytes());
    key
}
fn require_v2(tx: &NativeWrite) -> Result<()> {
    if !crate::schema::write_profile(tx)?.has_journal() {
        return Err(Error::Invalid(
            "authority journal requires an explicit format upgrade".into(),
        ));
    }
    Ok(())
}
fn require_v2_read(tx: &ReadTransaction) -> Result<()> {
    if !crate::schema::read_profile(tx)?.has_journal() {
        return Err(Error::Invalid(
            "authority journal requires an explicit format upgrade".into(),
        ));
    }
    Ok(())
}

fn check_anchor<T: ReadableTable<&'static [u8], &'static [u8]>>(
    anchors: &T,
    anchor: &TrustAnchor,
) -> Result<()> {
    let stored = anchors
        .get(anchor.domain().as_bytes().as_slice())?
        .ok_or_else(|| Error::Invalid("authority domain is not registered".into()))?;
    if stored.value() != anchor.root().as_bytes() {
        return Err(Error::Invalid(
            "caller trust root does not match the declared authority".into(),
        ));
    }
    Ok(())
}

fn actual_head<T: ReadableTable<&'static [u8], &'static [u8]>>(
    controls: &T,
    anchor: &TrustAnchor,
) -> Result<ContentId> {
    let start = control_key(anchor.domain(), 0);
    let end = control_key(anchor.domain(), u64::MAX);
    let Some(row) = controls
        .range(start.as_slice()..=end.as_slice())?
        .next_back()
    else {
        return Ok(anchor.head());
    };
    let (key, value) = row?;
    let key = key.value();
    if key.len() != 24 {
        return Err(Error::Integrity("invalid control index key".into()));
    }
    let sequence = u64::from_be_bytes(key[16..].try_into().expect("length checked"));
    if sequence == 0 || sequence > MAX_CONTROL_RECORDS as u64 {
        return Err(Error::Limit("authority control count"));
    }
    let control = decode_control(value.value())?;
    if control.record.sequence != sequence
        || control.record.domain != anchor.domain()
        || control.record.project != anchor.project()
    {
        return Err(Error::Integrity(
            "control index does not match its record".into(),
        ));
    }
    control.id().map_err(integrity)
}

fn replay<T: ReadableTable<&'static [u8], &'static [u8]>>(
    controls: &T,
    anchor: &TrustAnchor,
    through: Option<u64>,
    lifecycle: bool,
) -> Result<(PolicyState, BTreeMap<ContentId, u64>)> {
    let mut policy = PolicyState::new(anchor.clone());
    let mut checkpoints = BTreeMap::from([(policy.head(), 0)]);
    let start = control_key(anchor.domain(), 0);
    let end = control_key(anchor.domain(), through.unwrap_or(u64::MAX));
    for row in controls.range(start.as_slice()..=end.as_slice())? {
        let (key, value) = row?;
        let next = policy.records().len() as u64 + 1;
        if key.value() != control_key(anchor.domain(), next) {
            return Err(Error::Integrity(
                "noncontiguous authority control index".into(),
            ));
        }
        let control = decode_control(value.value())?;
        if !lifecycle && control.record.change.requires_credential_profile() {
            return Err(Error::Integrity(
                "lifecycle control exists outside its declared format".into(),
            ));
        }
        let head = policy.apply(control).map_err(integrity)?;
        checkpoints.insert(head, next);
    }
    if through.is_some_and(|sequence| sequence != policy.records().len() as u64) {
        return Err(Error::Integrity("missing authority checkpoint".into()));
    }
    Ok((policy, checkpoints))
}
fn load<T: ReadableTable<&'static [u8], &'static [u8]>>(
    controls: &T,
    anchor: &TrustAnchor,
    cache: &mut AuthorityCache,
    lifecycle: bool,
) -> Result<CachedAuthority> {
    let actual = actual_head(controls, anchor)?;
    if let Some(entry) = cache.take(anchor, actual, lifecycle) {
        return Ok(entry);
    }
    #[cfg(test)]
    {
        cache.current_replays += 1;
    }
    let (current, checkpoints) = replay(controls, anchor, None, lifecycle)?;
    #[cfg(test)]
    {
        cache.control_applications += current.records().len();
    }
    if lifecycle && !current.credential_proofs_required() {
        return Err(Error::Integrity(
            "credential lifecycle domain lacks signed activation".into(),
        ));
    }
    if current.head() != actual {
        return Err(Error::Integrity(
            "authority checkpoint disagrees with retained controls".into(),
        ));
    }
    Ok(CachedAuthority {
        anchor: anchor.clone(),
        current,
        checkpoints,
        historical: None,
        lifecycle,
    })
}
fn signing_policy<'a, T: ReadableTable<&'static [u8], &'static [u8]>>(
    entry: &'a mut CachedAuthority,
    controls: &T,
    checkpoint: ContentId,
) -> Result<&'a PolicyState> {
    if checkpoint == entry.current.head() {
        return Ok(&entry.current);
    }
    let sequence = *entry
        .checkpoints
        .get(&checkpoint)
        .ok_or_else(|| Error::Invalid("signing policy checkpoint is not retained".into()))?;
    if entry.historical.as_ref().map(PolicyState::head) != Some(checkpoint) {
        entry.historical =
            Some(replay(controls, &entry.anchor, Some(sequence), entry.lifecycle)?.0);
    }
    Ok(entry
        .historical
        .as_ref()
        .expect("historical checkpoint loaded"))
}
fn require_checkpoint(entry: &CachedAuthority, remembered: Option<ContentId>) -> Result<()> {
    if remembered.is_some_and(|checkpoint| !entry.checkpoints.contains_key(&checkpoint)) {
        return Err(Error::Invalid(
            "remembered policy checkpoint is absent from the verified history".into(),
        ));
    }
    Ok(())
}

fn proposal_decision(
    action: &SignedAction,
    historical: &PolicyState,
    current: &PolicyState,
) -> Result<PresentedPolicyDecision> {
    match check_admission(action, historical, current) {
        Ok(evidence) => Ok(PresentedPolicyDecision::Eligible { evidence }),
        Err(error) => {
            // A currently denied proposal is retainable only when historical
            // verification still succeeds. Eligible proposals need one check.
            verify_action(action, historical).map_err(invalid)?;
            Ok(PresentedPolicyDecision::Denied {
                reason: error.to_string(),
            })
        }
    }
}

pub(crate) struct AuthorityWrite<'a> {
    cache: std::sync::MutexGuard<'a, AuthorityCache>,
    entry: CachedAuthority,
}
impl AuthorityWrite<'_> {
    pub(crate) fn head(&self) -> ContentId {
        self.entry.current.head()
    }
    pub(crate) fn sequence(&self, checkpoint: ContentId) -> Result<u64> {
        self.entry
            .checkpoints
            .get(&checkpoint)
            .copied()
            .ok_or_else(|| Error::Integrity("authority checkpoint is not retained".into()))
    }
    pub(crate) fn decision(
        &mut self,
        tx: &NativeWrite,
        action: &SignedAction,
    ) -> Result<PresentedPolicyDecision> {
        let controls = tx.open_table(CONTROLS)?;
        signing_policy(&mut self.entry, &controls, action.body.policy)?;
        let historical = if action.body.policy == self.entry.current.head() {
            &self.entry.current
        } else {
            self.entry
                .historical
                .as_ref()
                .expect("signing checkpoint loaded")
        };
        crate::credential_store::presented_credential_decision(
            tx,
            action,
            proposal_decision(action, historical, &self.entry.current)?,
        )
    }
    /// First-application check only: old successful receipts retain their
    /// historical identity even when a legacy credential needs replacement.
    pub(crate) fn require_action_device(
        &self,
        tx: &NativeWrite,
        action: &SignedAction,
    ) -> Result<()> {
        if !crate::schema::write_profile(tx)?.has_credential_lifecycle() {
            return Ok(());
        }
        let binding = self
            .entry
            .current
            .binding(action.body.credential)
            .ok_or_else(|| Error::Invalid("action credential is not enrolled".into()))?;
        crate::credential_store::require_action_device(tx, action, binding)
    }
    pub(crate) fn verify_realized(
        &mut self,
        tx: &NativeWrite,
        action: &SignedAction,
        checkpoint: ContentId,
    ) -> Result<()> {
        let sequence = self.sequence(checkpoint)?;
        let controls = tx.open_table(CONTROLS)?;
        signing_policy(&mut self.entry, &controls, action.body.policy)?;
        let historical = if action.body.policy == self.entry.current.head() {
            &self.entry.current
        } else {
            self.entry
                .historical
                .as_ref()
                .expect("signing checkpoint loaded")
        };
        if checkpoint == self.entry.current.head() {
            check_admission(action, historical, &self.entry.current).map_err(integrity)?;
            crate::identity::action::require_realization_device(action, &self.entry.current)
                .map_err(integrity)?;
        } else if checkpoint == historical.head() {
            verify_action(action, historical).map_err(integrity)?;
            crate::identity::action::require_realization_device(action, historical)
                .map_err(integrity)?;
        } else {
            let realized = replay(
                &controls,
                &self.entry.anchor,
                Some(sequence),
                self.entry.lifecycle,
            )?
            .0;
            check_admission(action, historical, &realized).map_err(integrity)?;
            crate::identity::action::require_realization_device(action, &realized)
                .map_err(integrity)?;
        }
        Ok(())
    }
    pub(crate) fn retained_by_id(
        &self,
        tx: &NativeWrite,
        domain: DomainId,
        id: ActionId,
    ) -> Result<Option<RetainedAction>> {
        let table = tx.open_table(ACTIONS)?;
        let key = action_key(domain, id);
        let Some(row) = table.get(key.as_slice())? else {
            return Ok(None);
        };
        let retained = decode_retained(row.value())?;
        if retained.action.body.domain != domain || retained.action.body.id != id {
            return Err(Error::Integrity(
                "retained action key does not match signed content".into(),
            ));
        }
        Ok(Some(retained))
    }

    pub(crate) fn retained(
        &self,
        tx: &NativeWrite,
        action: &SignedAction,
    ) -> Result<Option<RetainedAction>> {
        let Some(retained) = self.retained_by_id(tx, action.body.domain, action.body.id)? else {
            return Ok(None);
        };
        if retained.action != *action {
            return Err(Error::Invalid(
                "action identifier was reused for different signed content".into(),
            ));
        }
        if self.sequence(retained.retained_policy)? < self.sequence(action.body.policy)? {
            return Err(Error::Integrity(
                "retention checkpoint precedes signing policy".into(),
            ));
        }
        Ok(Some(retained))
    }
    pub(crate) fn retain(&self, tx: &NativeWrite, action: &SignedAction) -> Result<RetainedAction> {
        if let Some(retained) = self.retained(tx, action)? {
            return Ok(retained);
        }
        let mut table = tx.open_table(ACTIONS)?;
        if table.len()? >= MAX_RETAINED_ACTIONS {
            return Err(Error::Limit("retained proposal count"));
        }
        let retained = RetainedAction {
            action: action.clone(),
            retained_policy: self.head(),
        };
        let bytes = canonical_json(&retained, MAX_ACTION_JSON_BYTES)?;
        table.insert(
            action_key(action.body.domain, action.body.id).as_slice(),
            bytes.as_slice(),
        )?;
        Ok(retained)
    }
    pub(crate) fn finish(mut self) {
        self.cache.store(self.entry);
    }
}

impl Repository {
    pub(crate) fn authority_in_transaction<'a>(
        &'a self,
        tx: &NativeWrite,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
    ) -> Result<AuthorityWrite<'a>> {
        self.check_storage_health()?;
        if anchor.project() != self.project {
            return Err(Error::Invalid("foreign authority project".into()));
        }
        require_v2(tx)?;
        check_anchor(&tx.open_table(ANCHORS)?, anchor)?;
        crate::credential_store::require_root_reservation(tx, *anchor.root())?;
        let controls = tx.open_table(CONTROLS)?;
        let mut cache = self
            .authority_cache
            .lock()
            .map_err(|_| Error::Storage("authority cache lock poisoned".into()))?;
        let entry = load(
            &controls,
            anchor,
            &mut cache,
            crate::schema::write_profile(tx)?.has_credential_lifecycle(),
        )?;
        require_checkpoint(&entry, remembered)?;
        Ok(AuthorityWrite { cache, entry })
    }

    /// Validate a new lifecycle domain before requesting an authority signer.
    /// This is a read-only preparation step; registration still rechecks the
    /// same project reservations and absence in its eventual writer transaction.
    pub fn prepare_lifecycle_authority(&self, anchor: &TrustAnchor) -> Result<PolicyState> {
        self.check_storage_health()?;
        if anchor.project() != self.project {
            return Err(Error::Invalid("foreign authority project".into()));
        }
        let tx = self.db.begin_read()?;
        if !crate::schema::read_profile(&tx)?.has_credential_lifecycle() {
            return Err(Error::Invalid(
                "new lifecycle authority preparation requires profile 4".into(),
            ));
        }
        let anchors = tx.open_table(ANCHORS)?;
        if let Some(row) = anchors.get(anchor.domain().as_bytes().as_slice())? {
            let bytes = row
                .value()
                .try_into()
                .map_err(|_| Error::Integrity("invalid declared authority key".into()))?;
            crate::identity::crypto::PublicKey::from_bytes(bytes).map_err(integrity)?;
            return Err(Error::Invalid(
                "new authority domain is already declared".into(),
            ));
        }
        if anchors.len()? >= MAX_AUTHORITIES {
            return Err(Error::Limit("authority domain count"));
        }
        let table = tx.open_table(crate::credential_store::PROJECT_CREDENTIALS)?;
        if let Some(row) = table.get(anchor.root().credential_id().as_bytes().as_slice())? {
            let reservation = crate::credential_store::decode_project_credential(row.value())?;
            if reservation.credential() != anchor.root().credential_id() {
                return Err(Error::Integrity(
                    "project credential index does not match its key".into(),
                ));
            }
            let expected = crate::credential_store::ProjectCredential {
                public_key: *anchor.root(),
                binding: crate::credential_store::ProjectCredentialBinding::AuthorityRoot,
            };
            if reservation != expected {
                return Err(Error::Invalid(
                    "new authority root conflicts with its permanent project reservation".into(),
                ));
            }
        }
        let controls = tx.open_table(CONTROLS)?;
        if actual_head(&controls, anchor)? != anchor.head() {
            return Err(Error::Integrity(
                "controls exist without an authority declaration".into(),
            ));
        }
        let actions = tx.open_table(ACTIONS)?;
        if actions
            .range(
                action_key(anchor.domain(), ActionId::from_bytes([0; 16])).as_slice()
                    ..=action_key(anchor.domain(), ActionId::from_bytes([255; 16])).as_slice(),
            )?
            .next()
            .is_some()
        {
            return Err(Error::Integrity(
                "proposals exist without an authority declaration".into(),
            ));
        }
        Ok(PolicyState::new(anchor.clone()))
    }

    /// Read one verified per-domain policy snapshot for offline administrative
    /// preparation. The caller pins trust and a known minimum checkpoint. A
    /// later mutation must still compare its expected policy in the writer.
    pub fn authority_policy_snapshot(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
    ) -> Result<PolicyState> {
        self.check_storage_health()?;
        self.authority_policy_snapshot_with_checkpoints(anchor, remembered.as_slice())
    }

    /// Enforce independent host and caller floors in the same verified lineage.
    /// All checkpoints must occur; hashes cannot be compared by numeric order.
    /// The current policy is reconstructed at most once and cloned once.
    pub fn authority_policy_snapshot_with_checkpoints(
        &self,
        anchor: &TrustAnchor,
        remembered: &[ContentId],
    ) -> Result<PolicyState> {
        self.check_storage_health()?;
        self.with_authority_policy(anchor, remembered, |entry, _| Ok(entry.current.clone()))
    }

    /// Verify a host pin and additional independently known floors against the
    /// actual retained lineage without cloning the full policy. Warm-cache
    /// checkpoint advancement borrows the current verified state directly;
    /// untrusted or changed histories still receive normal native validation.
    pub fn authority_checkpoint_advance(
        &self,
        pin: &TrustPin,
        remembered: &[ContentId],
    ) -> Result<VerifiedCheckpointAdvance> {
        self.check_storage_health()?;
        self.with_authority_policy(&pin.anchor(), remembered, |entry, _| {
            require_checkpoint(entry, Some(pin.checkpoint().head))?;
            pin.advance_verified_policy(&entry.current).map_err(invalid)
        })
    }

    /// Verify historical authorship and evaluate it against the policy
    /// presented by this replica, using the same verified lineage.
    pub(crate) fn evaluate_historical_authority_action(
        &self,
        anchor: &TrustAnchor,
        action: &SignedAction,
        remembered: Option<ContentId>,
    ) -> Result<(ContentId, PresentedPolicyDecision)> {
        self.with_authority_policy(anchor, remembered.as_slice(), |entry, controls| {
            signing_policy(entry, controls, action.body.policy)?;
            let historical = if action.body.policy == entry.current.head() {
                &entry.current
            } else {
                entry
                    .historical
                    .as_ref()
                    .expect("signing checkpoint loaded")
            };
            crate::identity::action::require_realization_device(action, historical)
                .map_err(invalid)?;
            let decision = proposal_decision(action, historical, &entry.current)?;
            let decision = match decision {
                PresentedPolicyDecision::Eligible { .. } => {
                    match crate::identity::action::require_realization_device(
                        action,
                        &entry.current,
                    ) {
                        Ok(()) => decision,
                        Err(error) => PresentedPolicyDecision::Denied {
                            reason: error.to_string(),
                        },
                    }
                }
                denied => denied,
            };
            Ok((entry.current.head(), decision))
        })
    }

    fn with_authority_policy<T>(
        &self,
        anchor: &TrustAnchor,
        remembered: &[ContentId],
        evaluate: impl FnOnce(
            &mut CachedAuthority,
            &redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
        ) -> Result<T>,
    ) -> Result<T> {
        self.check_storage_health()?;
        if remembered.len() > 16 {
            return Err(Error::Limit("independent remembered checkpoint count"));
        }
        if anchor.project() != self.project {
            return Err(Error::Invalid("foreign authority project".into()));
        }
        let tx = self.db.begin_read()?;
        require_v2_read(&tx)?;
        check_anchor(&tx.open_table(ANCHORS)?, anchor)?;
        let lifecycle = crate::schema::read_profile(&tx)?.has_credential_lifecycle();
        if lifecycle {
            let table = tx.open_table(crate::credential_store::PROJECT_CREDENTIALS)?;
            let row = table
                .get(anchor.root().credential_id().as_bytes().as_slice())?
                .ok_or_else(|| {
                    Error::Integrity(
                        "authority root lacks its permanent project reservation".into(),
                    )
                })?;
            let expected = crate::credential_store::ProjectCredential {
                public_key: *anchor.root(),
                binding: crate::credential_store::ProjectCredentialBinding::AuthorityRoot,
            };
            if crate::credential_store::decode_project_credential(row.value())? != expected {
                return Err(Error::Integrity(
                    "authority root conflicts with permanent project reservation".into(),
                ));
            }
        }
        let controls = tx.open_table(CONTROLS)?;
        let mut cache = self
            .authority_cache
            .lock()
            .map_err(|_| Error::Storage("authority cache lock poisoned".into()))?;
        let mut entry = load(&controls, anchor, &mut cache, lifecycle)?;
        for checkpoint in remembered {
            require_checkpoint(&entry, Some(*checkpoint))?;
        }
        let result = evaluate(&mut entry, &controls);
        cache.store(entry);
        result
    }

    /// Enumerate public declarations from one validated local snapshot.
    /// Results are untrusted data in domain order; importing these values must
    /// never establish host trust. Callers cross-check independently pinned roots.
    pub fn authority_declarations(&self) -> Result<Vec<TrustAnchor>> {
        self.check_storage_health()?;
        let tx = self.db.begin_read()?;
        if !crate::schema::read_profile(&tx)?.has_journal() {
            return Ok(Vec::new());
        }
        let anchors = tx.open_table(ANCHORS)?;
        if anchors.len()? > MAX_AUTHORITIES {
            return Err(Error::Limit("authority domain count"));
        }
        let mut result = Vec::with_capacity(anchors.len()? as usize);
        for row in anchors.iter()? {
            let (key, value) = row?;
            let domain = DomainId::from_bytes(
                key.value()
                    .try_into()
                    .map_err(|_| Error::Integrity("invalid declared authority domain".into()))?,
            );
            let public =
                crate::identity::crypto::PublicKey::from_bytes(value.value().try_into().map_err(
                    |_| Error::Integrity("invalid declared authority key length".into()),
                )?)
                .map_err(integrity)?;
            result.push(TrustAnchor::new(self.project, domain, public));
        }
        Ok(result)
    }

    /// Explicit atomic upgrade. Existing draft revisions remain byte-identical
    /// and unattributed. New authority tables initially contain no trusted root.
    pub fn enable_authority_journal(&self) -> Result<()> {
        self.check_storage_health()?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        let profile = crate::schema::write_profile(&tx)?;
        if profile.has_journal() {
            return require_v2(&tx);
        }
        let mut names = tx
            .list_tables()?
            .map(|table| table.name().to_owned())
            .collect::<Vec<_>>();
        names.sort();
        if names != profile.tables() || tx.list_multimap_tables()?.next().is_some() {
            return Err(Error::Integrity(
                "cannot upgrade unsupported repository tables".into(),
            ));
        }
        tx.open_table(ANCHORS)?;
        tx.open_table(CONTROLS)?;
        tx.open_table(ACTIONS)?;
        tx.open_table(META)?.insert(
            "format",
            profile.with_base(crate::schema::Profile::Journal).marker(),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Register a caller-pinned public root declaration. This does not transfer
    /// trust to another caller when the repository is copied or restored.
    pub fn register_authority(&self, anchor: TrustAnchor) -> Result<ContentId> {
        self.check_storage_health()?;
        let prepared = self.prepare_register_authority(anchor)?;
        let head = prepared.head().expect("registration has a head");
        prepared.commit()?;
        Ok(head)
    }

    /// Validate and stage registration in a native writer without committing.
    /// Drop to abort; commit only after a short host-local pending barrier.
    pub fn prepare_register_authority(
        &self,
        anchor: TrustAnchor,
    ) -> Result<PreparedPolicyWrite<'_>> {
        self.check_storage_health()?;
        if anchor.project() != self.project {
            return Err(Error::Invalid("foreign authority project".into()));
        }
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        require_v2(&tx)?;
        let mut anchors = tx.open_table(ANCHORS)?;
        let controls = tx.open_table(CONTROLS)?;
        let mut cache = self
            .authority_cache
            .lock()
            .map_err(|_| Error::Storage("authority cache lock poisoned".into()))?;
        if anchors
            .get(anchor.domain().as_bytes().as_slice())?
            .is_some()
        {
            check_anchor(&anchors, &anchor)?;
            crate::credential_store::require_root_reservation(&tx, *anchor.root())?;
            let entry = load(
                &controls,
                &anchor,
                &mut cache,
                crate::schema::write_profile(&tx)?.has_credential_lifecycle(),
            )?;
            let head = entry.current.head();
            cache.store(entry);
            return Ok(PreparedPolicyWrite::replay(Some(head), &self.db));
        }
        if crate::schema::write_profile(&tx)?.has_credential_lifecycle() {
            return Err(Error::Invalid(
                "new lifecycle domains require register_lifecycle_authority with signed activation"
                    .into(),
            ));
        }
        if anchors.len()? >= MAX_AUTHORITIES {
            return Err(Error::Limit("authority domain count"));
        }
        if actual_head(&controls, &anchor)? != anchor.head() {
            return Err(Error::Integrity(
                "controls exist without an authority declaration".into(),
            ));
        }
        let actions = tx.open_table(ACTIONS)?;
        let start = action_key(anchor.domain(), ActionId::from_bytes([0; 16]));
        let end = action_key(anchor.domain(), ActionId::from_bytes([255; 16]));
        if actions
            .range(start.as_slice()..=end.as_slice())?
            .next()
            .is_some()
        {
            return Err(Error::Integrity(
                "proposals exist without an authority declaration".into(),
            ));
        }
        if crate::schema::write_profile(&tx)?.has_credential_lifecycle() {
            crate::credential_store::reserve_root(&tx, *anchor.root())?;
        }
        anchors.insert(
            anchor.domain().as_bytes().as_slice(),
            anchor.root().as_bytes().as_slice(),
        )?;
        drop(actions);
        drop(controls);
        drop(anchors);
        let lifecycle = crate::schema::write_profile(&tx)?.has_credential_lifecycle();
        let head = anchor.head();
        let entry = CachedAuthority {
            current: PolicyState::new(anchor.clone()),
            anchor,
            checkpoints: BTreeMap::from([(head, 0)]),
            historical: None,
            lifecycle,
        };
        Ok(PreparedPolicyWrite::pending(
            tx,
            Some(head),
            Some(Box::new(move || cache.store(entry))),
        ))
    }

    /// Atomically register a new V4 domain and its signed proof requirement.
    /// Trust remains an independent caller input; replay returns the original
    /// activation identity after verifying its retained lineage.
    pub fn register_lifecycle_authority(
        &self,
        anchor: TrustAnchor,
        activation: SignedControlRecord,
    ) -> Result<ContentId> {
        self.check_storage_health()?;
        let prepared = self.prepare_register_lifecycle_authority(anchor, activation)?;
        let head = prepared.head().expect("registration has a head");
        prepared.commit()?;
        Ok(head)
    }

    /// Fully validate a V4 registration while retaining its uncommitted writer.
    /// No root, activation, or new cache entry is published until commit.
    pub fn prepare_register_lifecycle_authority(
        &self,
        anchor: TrustAnchor,
        activation: SignedControlRecord,
    ) -> Result<PreparedPolicyWrite<'_>> {
        self.check_storage_health()?;
        use crate::identity::policy::ControlChange;
        if anchor.project() != self.project
            || activation.record.project != self.project
            || activation.record.domain != anchor.domain()
            || activation.record.sequence != 1
            || activation.record.previous != anchor.head()
            || !matches!(
                activation.record.change,
                ControlChange::RequireCredentialProofs
            )
        {
            return Err(Error::Invalid(
                "invalid lifecycle authority activation context".into(),
            ));
        }
        let id = activation.id().map_err(invalid)?;
        let bytes = canonical_json(&activation, MAX_CONTROL_JSON_BYTES)?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        if !crate::schema::write_profile(&tx)?.has_credential_lifecycle() {
            return Err(Error::Invalid(
                "lifecycle authority registration requires profile 4".into(),
            ));
        }
        let mut anchors = tx.open_table(ANCHORS)?;
        let mut controls = tx.open_table(CONTROLS)?;
        let mut cache = self
            .authority_cache
            .lock()
            .map_err(|_| Error::Storage("authority cache lock poisoned".into()))?;
        if anchors
            .get(anchor.domain().as_bytes().as_slice())?
            .is_some()
        {
            check_anchor(&anchors, &anchor)?;
            crate::credential_store::require_root_reservation(&tx, *anchor.root())?;
            let entry = load(&controls, &anchor, &mut cache, true)?;
            let old = controls
                .get(control_key(anchor.domain(), 1).as_slice())?
                .ok_or_else(|| {
                    Error::Integrity("registered lifecycle authority lacks activation".into())
                })?;
            if old.value() != bytes || !entry.checkpoints.contains_key(&id) {
                return Err(Error::Invalid(
                    "authority registration activation differs from retained history".into(),
                ));
            }
            cache.store(entry);
            return Ok(PreparedPolicyWrite::replay(Some(id), &self.db));
        }
        if anchors.len()? >= MAX_AUTHORITIES {
            return Err(Error::Limit("authority domain count"));
        }
        if actual_head(&controls, &anchor)? != anchor.head() {
            return Err(Error::Integrity(
                "controls exist without an authority declaration".into(),
            ));
        }
        let actions = tx.open_table(ACTIONS)?;
        if actions
            .range(
                action_key(anchor.domain(), ActionId::from_bytes([0; 16])).as_slice()
                    ..=action_key(anchor.domain(), ActionId::from_bytes([255; 16])).as_slice(),
            )?
            .next()
            .is_some()
        {
            return Err(Error::Integrity(
                "proposals exist without an authority declaration".into(),
            ));
        }
        let mut policy = PolicyState::new(anchor.clone());
        policy.apply(activation).map_err(invalid)?;
        crate::credential_store::reserve_root(&tx, *anchor.root())?;
        anchors.insert(
            anchor.domain().as_bytes().as_slice(),
            anchor.root().as_bytes().as_slice(),
        )?;
        controls.insert(control_key(anchor.domain(), 1).as_slice(), bytes.as_slice())?;
        drop(actions);
        drop(controls);
        drop(anchors);
        let entry = CachedAuthority {
            checkpoints: BTreeMap::from([(anchor.head(), 0), (id, 1)]),
            anchor,
            current: policy,
            historical: None,
            lifecycle: true,
        };
        Ok(PreparedPolicyWrite::pending(
            tx,
            Some(id),
            Some(Box::new(move || cache.store(entry))),
        ))
    }

    /// Retain one strictly chained control record. An exact replay retrieves
    /// its original record identity, even after later policy changes.
    pub fn append_control(
        &self,
        anchor: &TrustAnchor,
        expected_policy: ContentId,
        record: SignedControlRecord,
    ) -> Result<ContentId> {
        self.check_storage_health()?;
        self.append_control_with_checkpoint(anchor, None, expected_policy, record)
    }

    /// Additionally reject a policy history missing the caller's independently
    /// remembered checkpoint. An extending history is allowed; unseen updates
    /// remain unknowable. The guard and write share one database transaction.
    pub fn append_control_with_checkpoint(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        expected_policy: ContentId,
        record: SignedControlRecord,
    ) -> Result<ContentId> {
        self.check_storage_health()?;
        let prepared =
            self.prepare_control_with_checkpoint(anchor, remembered, expected_policy, record)?;
        let head = prepared.head().expect("control has a head");
        prepared.commit()?;
        Ok(head)
    }

    /// Execute every native control/profile/reservation check in the actual
    /// writer, but defer commit and cache publication. Dropping aborts all rows.
    /// The writer may span a short host-local pending fsync, never a prompt or
    /// network operation; do not call another repository method while holding it.
    pub fn prepare_control_with_checkpoint(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        expected_policy: ContentId,
        record: SignedControlRecord,
    ) -> Result<PreparedPolicyWrite<'_>> {
        self.check_storage_health()?;
        if anchor.project() != self.project {
            return Err(Error::Invalid("foreign authority project".into()));
        }
        if record.record.project != anchor.project()
            || record.record.domain != anchor.domain()
            || record.record.previous != expected_policy
        {
            return Err(Error::Invalid(
                "control context does not match caller expectation".into(),
            ));
        }
        record.id().map_err(invalid)?;
        let bytes = canonical_json(&record, MAX_CONTROL_JSON_BYTES)?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        require_v2(&tx)?;
        check_anchor(&tx.open_table(ANCHORS)?, anchor)?;
        crate::credential_store::require_root_reservation(&tx, *anchor.root())?;
        let mut controls = tx.open_table(CONTROLS)?;
        let mut cache = self
            .authority_cache
            .lock()
            .map_err(|_| Error::Storage("authority cache lock poisoned".into()))?;
        let mut entry = load(
            &controls,
            anchor,
            &mut cache,
            crate::schema::write_profile(&tx)?.has_credential_lifecycle(),
        )?;
        require_checkpoint(&entry, remembered)?;
        let key = control_key(anchor.domain(), record.record.sequence);
        if let Some(old) = controls.get(key.as_slice())? {
            if old.value() != bytes {
                return Err(Error::Invalid(
                    "control sequence was reused for different content".into(),
                ));
            }
            let head = decode_control(old.value())?.id().map_err(integrity)?;
            if !entry.checkpoints.contains_key(&head) {
                return Err(Error::Integrity(
                    "replayed control is not in the verified chain".into(),
                ));
            }
            crate::credential_store::validate_control_index(&tx, &record, &entry.current, true)?;
            cache.store(entry);
            return Ok(PreparedPolicyWrite::replay(Some(head), &self.db));
        }
        if entry.current.head() != expected_policy {
            return Err(Error::HeadChanged);
        }
        crate::credential_store::validate_control_index(&tx, &record, &entry.current, false)?;
        let head = entry.current.apply(record.clone()).map_err(invalid)?;
        crate::credential_store::retain_control_reservations(&tx, &record)?;
        entry
            .checkpoints
            .insert(head, entry.current.records().len() as u64);
        controls.insert(key.as_slice(), bytes.as_slice())?;
        drop(controls);
        Ok(PreparedPolicyWrite::pending(
            tx,
            Some(head),
            Some(Box::new(move || cache.store(entry))),
        ))
    }

    /// Save historically verified signed evidence as a proposal. Permission at
    /// the presented current policy is reported separately and may be denied.
    pub fn retain_action(
        &self,
        anchor: &TrustAnchor,
        action: SignedAction,
    ) -> Result<RetainedActionReceipt> {
        self.check_storage_health()?;
        self.retain_action_with_checkpoint(anchor, None, action)
    }

    /// Additionally reject a policy history missing the caller's independently
    /// remembered checkpoint. An extending history is allowed; unseen updates
    /// remain unknowable. The guard and write share one database transaction.
    pub fn retain_action_with_checkpoint(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        action: SignedAction,
    ) -> Result<RetainedActionReceipt> {
        self.check_storage_health()?;
        if anchor.project() != self.project {
            return Err(Error::Invalid("foreign authority project".into()));
        }
        if action.body.project != anchor.project() || action.body.domain != anchor.domain() {
            return Err(Error::Invalid(
                "action context does not match caller trust".into(),
            ));
        }
        action.body.validate().map_err(invalid)?;
        canonical_json(&action, MAX_ACTION_JSON_BYTES)?;
        let signed_content = action.content_id().map_err(invalid)?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        require_v2(&tx)?;
        check_anchor(&tx.open_table(ANCHORS)?, anchor)?;
        crate::credential_store::require_root_reservation(&tx, *anchor.root())?;
        let controls = tx.open_table(CONTROLS)?;
        let mut actions = tx.open_table(ACTIONS)?;
        let mut cache = self
            .authority_cache
            .lock()
            .map_err(|_| Error::Storage("authority cache lock poisoned".into()))?;
        let mut entry = load(
            &controls,
            anchor,
            &mut cache,
            crate::schema::write_profile(&tx)?.has_credential_lifecycle(),
        )?;
        require_checkpoint(&entry, remembered)?;
        let key = action_key(anchor.domain(), action.body.id);
        let existing = actions
            .get(key.as_slice())?
            .map(|value| value.value().to_vec());
        let (retained_policy, replayed) = if let Some(bytes) = existing {
            let retained = decode_retained(&bytes)?;
            if retained.action != action {
                return Err(Error::Invalid(
                    "action identifier was reused for different signed content".into(),
                ));
            }
            let retained_sequence = entry
                .checkpoints
                .get(&retained.retained_policy)
                .ok_or_else(|| {
                    Error::Integrity(
                        "retention checkpoint is not in the verified policy chain".into(),
                    )
                })?;
            let signing_sequence = entry.checkpoints.get(&action.body.policy).ok_or_else(|| {
                Error::Integrity("signing checkpoint is not in the verified policy chain".into())
            })?;
            if retained_sequence < signing_sequence {
                return Err(Error::Integrity(
                    "retention checkpoint precedes signing policy".into(),
                ));
            }
            (retained.retained_policy, true)
        } else {
            if actions.len()? >= MAX_RETAINED_ACTIONS {
                return Err(Error::Limit("retained proposal count"));
            }
            (entry.current.head(), false)
        };
        signing_policy(&mut entry, &controls, action.body.policy)?;
        // End the mutable entry borrow before borrowing its two snapshots.
        let historical = if action.body.policy == entry.current.head() {
            &entry.current
        } else {
            entry
                .historical
                .as_ref()
                .expect("signing checkpoint loaded")
        };
        let decision = crate::credential_store::presented_credential_decision(
            &tx,
            &action,
            proposal_decision(&action, historical, &entry.current)?,
        )?;
        if !replayed {
            let value = canonical_json(
                &RetainedAction {
                    action: action.clone(),
                    retained_policy,
                },
                MAX_ACTION_JSON_BYTES,
            )?;
            actions.insert(key.as_slice(), value.as_slice())?;
        }
        drop(actions);
        drop(controls);
        if !replayed {
            tx.commit()?;
        }
        let receipt = RetainedActionReceipt {
            action: action.body.id,
            signed_content,
            retained_policy,
            presented_policy: entry.current.head(),
            presented_policy_decision: decision,
            durability: "local-durable-proposal",
            shared_admission: false,
            content_closure_verified: false,
            replayed,
        };
        cache.store(entry);
        Ok(receipt)
    }

    /// Atomically retain a bounded proposal batch. Inputs must have unique
    /// action identifiers, including identical duplicates. Existing exact
    /// retries are allowed. Receipts follow input order; historical policies
    /// are evaluated in checkpoint order with one replay, not one per action.
    pub fn retain_actions(
        &self,
        anchor: &TrustAnchor,
        actions: Vec<SignedAction>,
    ) -> Result<Vec<RetainedActionReceipt>> {
        self.check_storage_health()?;
        self.retain_actions_with_checkpoint(anchor, None, actions)
    }

    /// Additionally reject a policy history missing the caller's independently
    /// remembered checkpoint. An extending history is allowed; unseen updates
    /// remain unknowable. The guard and write share one database transaction.
    pub fn retain_actions_with_checkpoint(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        actions: Vec<SignedAction>,
    ) -> Result<Vec<RetainedActionReceipt>> {
        self.check_storage_health()?;
        if anchor.project() != self.project {
            return Err(Error::Invalid("foreign authority project".into()));
        }
        if actions.is_empty() {
            return Err(Error::Invalid("proposal batch must not be empty".into()));
        }
        if actions.len() > MAX_AUTHORITY_BATCH_ACTIONS {
            return Err(Error::Limit("authority batch action count"));
        }
        let mut identifiers = BTreeSet::new();
        let mut encoded_bytes = 0usize;
        for action in &actions {
            if action.body.project != anchor.project() || action.body.domain != anchor.domain() {
                return Err(Error::Invalid(
                    "action context does not match caller trust".into(),
                ));
            }
            if !identifiers.insert(action.body.id) {
                return Err(Error::Invalid(
                    "duplicate action identifier in proposal batch".into(),
                ));
            }
            action.body.validate().map_err(invalid)?;
            let bytes = canonical_json(
                &RetainedAction {
                    action: action.clone(),
                    retained_policy: ContentId::from_bytes([0; 32]),
                },
                MAX_ACTION_JSON_BYTES,
            )?;
            encoded_bytes = encoded_bytes
                .checked_add(bytes.len())
                .ok_or(Error::Limit("authority batch bytes"))?;
            if encoded_bytes > MAX_AUTHORITY_BATCH_BYTES {
                return Err(Error::Limit("authority batch bytes"));
            }
        }
        struct Pending {
            action: SignedAction,
            signed_content: ContentId,
            retained_policy: ContentId,
            replayed: bool,
        }
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        require_v2(&tx)?;
        check_anchor(&tx.open_table(ANCHORS)?, anchor)?;
        crate::credential_store::require_root_reservation(&tx, *anchor.root())?;
        let controls = tx.open_table(CONTROLS)?;
        let mut table = tx.open_table(ACTIONS)?;
        let mut cache = self
            .authority_cache
            .lock()
            .map_err(|_| Error::Storage("authority cache lock poisoned".into()))?;
        let mut entry = load(
            &controls,
            anchor,
            &mut cache,
            crate::schema::write_profile(&tx)?.has_credential_lifecycle(),
        )?;
        require_checkpoint(&entry, remembered)?;
        let current_head = entry.current.head();
        let current_sequence = entry.current.records().len() as u64;
        let mut pending = Vec::with_capacity(actions.len());
        let mut groups: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
        let mut new_rows = 0u64;
        for action in actions {
            let signed_content = action.content_id().map_err(invalid)?;
            let sequence = *entry.checkpoints.get(&action.body.policy).ok_or_else(|| {
                Error::Invalid("signing policy checkpoint is not retained".into())
            })?;
            let key = action_key(anchor.domain(), action.body.id);
            let (retained_policy, replayed) = if let Some(row) = table.get(key.as_slice())? {
                let retained = decode_retained(row.value())?;
                if retained.action != action {
                    return Err(Error::Invalid(
                        "action identifier was reused for different signed content".into(),
                    ));
                }
                let retained_sequence = *entry
                    .checkpoints
                    .get(&retained.retained_policy)
                    .ok_or_else(|| {
                        Error::Integrity(
                            "retention checkpoint is not in the verified policy chain".into(),
                        )
                    })?;
                if retained_sequence < sequence {
                    return Err(Error::Integrity(
                        "retention checkpoint precedes signing policy".into(),
                    ));
                }
                (retained.retained_policy, true)
            } else {
                new_rows += 1;
                (current_head, false)
            };
            groups.entry(sequence).or_default().push(pending.len());
            pending.push(Pending {
                action,
                signed_content,
                retained_policy,
                replayed,
            });
        }
        if table
            .len()?
            .checked_add(new_rows)
            .ok_or(Error::Limit("retained proposal count"))?
            > MAX_RETAINED_ACTIONS
        {
            return Err(Error::Limit("retained proposal count"));
        }
        let mut receipts = vec![None; pending.len()];
        let first_historical = groups
            .keys()
            .copied()
            .find(|sequence| *sequence < current_sequence);
        let mut historical = first_historical.map(|first| match entry.historical.take() {
            Some(policy) if policy.records().len() as u64 <= first => policy,
            _ => PolicyState::new(anchor.clone()),
        });
        for (sequence, indices) in groups {
            let signing = if sequence == current_sequence {
                &entry.current
            } else {
                let policy = historical
                    .as_mut()
                    .expect("historical group initializes replay");
                while (policy.records().len() as u64) < sequence {
                    let key = control_key(anchor.domain(), policy.records().len() as u64 + 1);
                    let row = controls.get(key.as_slice())?.ok_or_else(|| {
                        Error::Integrity("missing historical control record".into())
                    })?;
                    policy
                        .apply(decode_control(row.value())?)
                        .map_err(integrity)?;
                    #[cfg(test)]
                    {
                        cache.control_applications += 1;
                    }
                }
                policy
            };
            for index in indices {
                let item = &pending[index];
                let decision = crate::credential_store::presented_credential_decision(
                    &tx,
                    &item.action,
                    proposal_decision(&item.action, signing, &entry.current)?,
                )?;
                receipts[index] = Some(RetainedActionReceipt {
                    action: item.action.body.id,
                    signed_content: item.signed_content,
                    retained_policy: item.retained_policy,
                    presented_policy: current_head,
                    presented_policy_decision: decision,
                    durability: "local-durable-proposal",
                    shared_admission: false,
                    content_closure_verified: false,
                    replayed: item.replayed,
                });
            }
        }
        for item in pending {
            if !item.replayed {
                let key = action_key(anchor.domain(), item.action.body.id);
                let bytes = canonical_json(
                    &RetainedAction {
                        action: item.action,
                        retained_policy: item.retained_policy,
                    },
                    MAX_ACTION_JSON_BYTES,
                )?;
                table.insert(key.as_slice(), bytes.as_slice())?;
            }
        }
        drop(table);
        drop(controls);
        // A failed commit discards both the staged rows and the cache entry.
        if new_rows != 0 {
            tx.commit()?;
        }
        if historical.is_some() {
            entry.historical = historical;
        }
        cache.store(entry);
        receipts
            .into_iter()
            .map(|receipt| {
                receipt.ok_or_else(|| Error::Integrity("missing proposal batch receipt".into()))
            })
            .collect()
    }

    /// Read public proposal evidence without establishing trust or admission.
    pub fn retained_action(&self, domain: DomainId, id: ActionId) -> Result<RetainedAction> {
        self.check_storage_health()?;
        let tx = self.db.begin_read()?;
        require_v2_read(&tx)?;
        let actions = tx.open_table(ACTIONS)?;
        let key = action_key(domain, id);
        let row = actions
            .get(key.as_slice())?
            .ok_or_else(|| Error::Invalid("retained proposal does not exist".into()))?;
        let retained = decode_retained(row.value())?;
        if retained.action.body.project != self.project
            || retained.action.body.domain != domain
            || retained.action.body.id != id
        {
            return Err(Error::Integrity(
                "proposal index does not match its signed evidence".into(),
            ));
        }
        Ok(retained)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{
        action::{
            ACTION_VERSION, ActionBody, CANONICAL_PROFILE, EditIntent, Operation, SigningIntent,
            sign_action,
        },
        crypto::{MemorySigner, Signature, Signer},
        policy::{ControlChange, Permission, Subject},
    };
    use crate::{
        BranchId, Change, CommitRequest, ElementId, NodeId, ProjectId, SessionId, TransactionId,
        UserId,
    };

    struct Fixture {
        directory: tempfile::TempDir,
        repo: Repository,
        anchor: TrustAnchor,
        policy: PolicyState,
        root: MemorySigner,
        user: MemorySigner,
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
            assert_eq!(
                repo.register_authority(anchor.clone()).unwrap(),
                anchor.head()
            );
            Self {
                directory,
                repo,
                policy: PolicyState::new(anchor.clone()),
                anchor,
                root,
                user: MemorySigner::from_seed([4; 32]),
            }
        }
        fn apply(&mut self, change: ControlChange) -> SignedControlRecord {
            let record = self
                .policy
                .prepare_control(change, self.root.public_key().credential_id());
            let confirmation = record.digest().unwrap();
            let signed =
                SignedControlRecord::sign_record(record, &mut self.root, confirmation).unwrap();
            let old = self.policy.head();
            let head = self
                .repo
                .append_control(&self.anchor, old, signed.clone())
                .unwrap();
            assert_eq!(head, self.policy.apply(signed.clone()).unwrap());
            signed
        }
        fn enroll(&mut self) -> SignedControlRecord {
            self.apply(ControlChange::Enroll {
                subject: actor(),
                public_key: self.user.public_key(),
                permissions: vec![Permission::Edit],
            })
        }
        fn action(&mut self, id: u8) -> SignedAction {
            let body = ActionBody {
                version: ACTION_VERSION,
                profile: CANONICAL_PROFILE,
                project: self.anchor.project(),
                domain: self.anchor.domain(),
                id: ActionId::from_bytes([id; 16]),
                actor: actor(),
                credential: self.user.public_key().credential_id(),
                node: NodeId::from_bytes([5; 16]),
                session: SessionId::from_bytes([6; 16]),
                policy: self.policy.head(),
                claimed_timestamp: None,
                sources: vec![],
                operation: Operation::Edit(EditIntent {
                    branch: BranchId::from_bytes([7; 16]),
                    observed_base: hash(8),
                    read_set: hash(9),
                    change_set: hash(id),
                    resource_root: hash(10),
                }),
            };
            sign_action(body, &mut self.user, SigningIntent::Routine).unwrap()
        }
    }
    fn actor() -> Subject {
        Subject::User(UserId::from_bytes([11; 16]))
    }
    fn hash(byte: u8) -> ContentId {
        ContentId::from_bytes([byte; 32])
    }

    #[test]
    fn uncertain_storage_blocks_warm_policy_and_exact_proposal_acknowledgments() {
        let mut f = Fixture::new();
        f.enroll();
        let action = f.action(19);
        f.repo.retain_action(&f.anchor, action.clone()).unwrap();
        f.repo.authority_policy_snapshot(&f.anchor, None).unwrap();
        let captures = f.repo.db.capture_count();
        f.repo.db.force_uncertain_for_test();
        assert!(matches!(
            f.repo.authority_policy_snapshot(&f.anchor, None),
            Err(Error::StorageUncertain(_))
        ));
        assert!(matches!(
            f.repo.retain_action(&f.anchor, action),
            Err(Error::StorageUncertain(_))
        ));
        assert!(matches!(
            f.repo.retain_actions(&f.anchor, vec![]),
            Err(Error::StorageUncertain(_))
        ));
        assert_eq!(f.repo.db.capture_count(), captures);
    }

    #[test]
    fn upgrade_is_explicit_atomic_and_preserves_existing_draft_identity() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repo");
        let project = ProjectId::from_bytes([1; 16]);
        let repo = Repository::create(&path, project).unwrap();
        let draft = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([1; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([1; 16]),
                    expected: None,
                    value: Some(b"original draft".to_vec()),
                }],
                message: "Draft before authority enrollment".into(),
            })
            .unwrap();
        let before = repo.revision(draft.revision).unwrap().encode();
        let root = MemorySigner::from_seed([2; 32]);
        let anchor = TrustAnchor::new(project, DomainId::from_bytes([3; 16]), root.public_key());
        assert!(repo.register_authority(anchor.clone()).is_err());
        assert_eq!(
            repo.db.begin_read().unwrap().list_tables().unwrap().count(),
            4
        );
        let captures = repo.db.capture_count();
        repo.enable_authority_journal().unwrap();
        assert_eq!(repo.db.capture_count(), captures + 1);
        let capture = repo.db.last_capture().unwrap();
        assert_eq!(capture.creates, 3);
        assert_eq!(capture.sets, 1);
        assert_eq!(capture.records, capture.creates + capture.sets);
        repo.enable_authority_journal().unwrap();
        assert_eq!(repo.db.capture_count(), captures + 1);
        assert_eq!(repo.head("main").unwrap(), Some(draft.revision));
        assert_eq!(repo.revision(draft.revision).unwrap().encode(), before);
        assert_eq!(
            repo.value(draft.revision, ElementId::from_bytes([1; 16]))
                .unwrap(),
            Some(b"original draft".to_vec())
        );
        assert_eq!(
            repo.register_authority(anchor).unwrap(),
            TrustAnchor::new(project, DomainId::from_bytes([3; 16]), root.public_key()).head()
        );
        assert_eq!(repo.db.capture_count(), captures + 2);
        let capture = repo.db.last_capture().unwrap();
        assert_eq!(capture.creates, 0);
        assert_eq!(capture.sets, 1);
        drop(repo);
        let reopened = Repository::open(path).unwrap();
        assert_eq!(reopened.head("main").unwrap(), Some(draft.revision));
        assert_eq!(reopened.revision(draft.revision).unwrap().encode(), before);
    }

    #[test]
    fn controls_and_atomic_proposal_batches_publish_only_successful_mutation_captures() {
        let mut f = Fixture::new();
        let before = f.repo.db.capture_count();
        let enrolled = f.enroll();
        assert_eq!(f.repo.db.capture_count(), before + 1);
        let capture = f.repo.db.last_capture().unwrap();
        assert_eq!((capture.creates, capture.sets, capture.records), (0, 1, 1));
        assert_eq!(
            f.repo
                .authority_policy_snapshot(&f.anchor, None)
                .unwrap()
                .head(),
            enrolled.id().unwrap()
        );
        let actions = vec![f.action(21), f.action(22)];
        let receipts = f.repo.retain_actions(&f.anchor, actions.clone()).unwrap();
        assert_eq!(f.repo.db.capture_count(), before + 2);
        let capture = f.repo.db.last_capture().unwrap();
        assert_eq!((capture.creates, capture.sets, capture.records), (0, 2, 2));
        for (action, receipt) in actions.iter().zip(&receipts) {
            assert_eq!(receipt.signed_content, action.content_id().unwrap());
            assert_eq!(
                f.repo
                    .retained_action(f.anchor.domain(), action.body.id)
                    .unwrap()
                    .action,
                *action
            );
        }
        assert_eq!(f.repo.head("main").unwrap(), None);
        let replay = f.repo.retain_actions(&f.anchor, actions).unwrap();
        assert!(replay.iter().all(|receipt| receipt.replayed));
        assert_eq!(f.repo.db.capture_count(), before + 2);
        let valid = f.action(23);
        let mut invalid = f.action(24);
        invalid.signature = Signature::from_bytes([0; 64]);
        assert!(
            f.repo
                .retain_actions(&f.anchor, vec![valid.clone(), invalid])
                .is_err()
        );
        assert_eq!(f.repo.db.capture_count(), before + 2);
        assert!(
            f.repo
                .retained_action(f.anchor.domain(), valid.body.id)
                .is_err()
        );
    }

    #[test]
    fn proposal_retention_is_durable_without_model_or_branch_effects() {
        let mut f = Fixture::new();
        f.enroll();
        let action = f.action(12);
        let head = f.repo.head("main").unwrap();
        let receipt = f.repo.retain_action(&f.anchor, action.clone()).unwrap();
        assert_eq!(receipt.durability, "local-durable-proposal");
        assert!(!receipt.shared_admission);
        assert!(!receipt.replayed);
        assert!(matches!(
            receipt.presented_policy_decision,
            PresentedPolicyDecision::Eligible { .. }
        ));
        assert_eq!(receipt.retained_policy, f.policy.head());
        assert_eq!(receipt.signed_content, action.content_id().unwrap());
        assert_eq!(f.repo.head("main").unwrap(), head);
        assert_eq!(
            f.repo
                .retained_action(f.anchor.domain(), action.body.id)
                .unwrap()
                .action,
            action
        );
        let path = f.directory.path().join("repo");
        drop(f.repo);
        let reopened = Repository::open(path).unwrap();
        assert_eq!(
            reopened
                .retained_action(f.anchor.domain(), action.body.id)
                .unwrap()
                .action,
            action
        );
        assert_eq!(reopened.head("main").unwrap(), head);
    }

    #[test]
    fn revoked_proposal_remains_retainable_but_is_not_currently_eligible() {
        let mut f = Fixture::new();
        f.enroll();
        let action = f.action(12);
        let credential = f.user.public_key().credential_id();
        f.apply(ControlChange::Revoke { credential });
        let receipt = f.repo.retain_action(&f.anchor, action.clone()).unwrap();
        assert!(matches!(
            receipt.presented_policy_decision,
            PresentedPolicyDecision::Denied { .. }
        ));
        assert_eq!(receipt.retained_policy, f.policy.head());
        assert_eq!(
            f.repo
                .retained_action(f.anchor.domain(), action.body.id)
                .unwrap()
                .action,
            action
        );
        assert_eq!(f.repo.head("main").unwrap(), None);
    }

    #[test]
    fn exact_proposal_retry_retains_original_checkpoint_after_revocation() {
        let mut f = Fixture::new();
        f.enroll();
        let action = f.action(12);
        let first = f.repo.retain_action(&f.anchor, action.clone()).unwrap();
        f.apply(ControlChange::Revoke {
            credential: f.user.public_key().credential_id(),
        });
        let retry = f.repo.retain_action(&f.anchor, action).unwrap();
        assert!(retry.replayed);
        assert_eq!(retry.retained_policy, first.retained_policy);
        assert_eq!(retry.signed_content, first.signed_content);
        assert_ne!(retry.presented_policy, first.presented_policy);
        assert!(matches!(
            retry.presented_policy_decision,
            PresentedPolicyDecision::Denied { .. }
        ));
        assert_eq!(
            f.repo
                .db
                .begin_read()
                .unwrap()
                .open_table(ACTIONS)
                .unwrap()
                .len()
                .unwrap(),
            1
        );
    }

    #[test]
    fn action_id_reuse_and_forged_signatures_fail_without_overwriting_evidence() {
        let mut f = Fixture::new();
        f.enroll();
        let action = f.action(12);
        f.repo.retain_action(&f.anchor, action.clone()).unwrap();
        let mut changed = action.body.clone();
        changed.claimed_timestamp = Some(123);
        let changed = sign_action(changed, &mut f.user, SigningIntent::Routine).unwrap();
        assert!(f.repo.retain_action(&f.anchor, changed).is_err());
        let mut forged = f.action(13);
        forged.signature = Signature::from_bytes([0; 64]);
        assert!(f.repo.retain_action(&f.anchor, forged).is_err());
        assert_eq!(
            f.repo
                .retained_action(f.anchor.domain(), action.body.id)
                .unwrap()
                .action,
            action
        );
        assert_eq!(
            f.repo
                .db
                .begin_read()
                .unwrap()
                .open_table(ACTIONS)
                .unwrap()
                .len()
                .unwrap(),
            1
        );
    }

    #[test]
    fn new_authority_preparation_is_read_only_exact_and_profile_gated() {
        let mut f = Fixture::new();
        f.enroll();
        let branch = crate::BranchBinding {
            name: "main".into(),
            branch: BranchId::from_bytes([80; 16]),
            domain: f.anchor.domain(),
        };
        let candidate = TrustAnchor::new(
            f.anchor.project(),
            DomainId::from_bytes([81; 16]),
            f.root.public_key(),
        );
        assert!(f.repo.prepare_lifecycle_authority(&candidate).is_err());
        f.repo.enable_signed_realization(&[branch]).unwrap();
        let body = f.policy.prepare_control(
            ControlChange::RequireCredentialProofs,
            f.root.public_key().credential_id(),
        );
        let digest = body.digest().unwrap();
        let activation = SignedControlRecord::sign_record(body, &mut f.root, digest).unwrap();
        f.repo.enable_credential_lifecycle(&[activation]).unwrap();
        let initial = f.repo.prepare_lifecycle_authority(&candidate).unwrap();
        assert_eq!(initial.head(), candidate.head());
        assert!(initial.records().is_empty());
        assert!(!initial.credential_proofs_required());
        assert!(f.repo.authority_policy_snapshot(&candidate, None).is_err());
        assert!(f.repo.prepare_lifecycle_authority(&f.anchor).is_err());
        let substituted =
            TrustAnchor::new(f.anchor.project(), f.anchor.domain(), f.user.public_key());
        assert!(f.repo.prepare_lifecycle_authority(&substituted).is_err());
        let foreign = TrustAnchor::new(
            ProjectId::from_bytes([82; 16]),
            candidate.domain(),
            *candidate.root(),
        );
        assert!(f.repo.prepare_lifecycle_authority(&foreign).is_err());
        let user_root = TrustAnchor::new(
            f.anchor.project(),
            DomainId::from_bytes([83; 16]),
            f.user.public_key(),
        );
        assert!(f.repo.prepare_lifecycle_authority(&user_root).is_err());
        assert_eq!(
            f.repo
                .verify(crate::MaintenanceLimits::default())
                .unwrap()
                .authorities,
            1
        );
    }

    #[test]
    fn new_authority_preparation_propagates_registry_corruption_and_domain_budget() {
        let mut f = Fixture::new();
        f.repo
            .enable_signed_realization(&[crate::BranchBinding {
                name: "main".into(),
                branch: BranchId::from_bytes([84; 16]),
                domain: f.anchor.domain(),
            }])
            .unwrap();
        let body = f.policy.prepare_control(
            ControlChange::RequireCredentialProofs,
            f.root.public_key().credential_id(),
        );
        let digest = body.digest().unwrap();
        let activation = SignedControlRecord::sign_record(body, &mut f.root, digest).unwrap();
        f.repo.enable_credential_lifecycle(&[activation]).unwrap();
        let candidate = TrustAnchor::new(
            f.anchor.project(),
            DomainId::from_bytes([85; 16]),
            f.user.public_key(),
        );
        let tx = f.repo.db.begin_write().unwrap();
        tx.open_table(crate::credential_store::PROJECT_CREDENTIALS)
            .unwrap()
            .insert(
                candidate.root().credential_id().as_bytes().as_slice(),
                b"invalid".as_slice(),
            )
            .unwrap();
        tx.commit().unwrap();
        assert!(matches!(
            f.repo.prepare_lifecycle_authority(&candidate),
            Err(Error::Integrity(_))
        ));
        let tx = f.repo.db.begin_write().unwrap();
        let mut anchors = tx.open_table(ANCHORS).unwrap();
        for number in 1000..2023u128 {
            anchors
                .insert(
                    DomainId::from_bytes(number.to_be_bytes())
                        .as_bytes()
                        .as_slice(),
                    f.root.public_key().as_bytes().as_slice(),
                )
                .unwrap();
        }
        drop(anchors);
        tx.commit().unwrap();
        assert!(matches!(
            f.repo.prepare_lifecycle_authority(&candidate),
            Err(Error::Limit(_))
        ));
    }

    #[test]
    fn caller_root_project_and_domain_are_required_for_every_write() {
        let mut f = Fixture::new();
        f.enroll();
        let action = f.action(12);
        let wrong_root = TrustAnchor::new(
            f.anchor.project(),
            f.anchor.domain(),
            MemorySigner::from_seed([99; 32]).public_key(),
        );
        assert!(f.repo.register_authority(wrong_root.clone()).is_err());
        assert!(f.repo.retain_action(&wrong_root, action.clone()).is_err());
        let wrong_domain = TrustAnchor::new(
            f.anchor.project(),
            DomainId::from_bytes([99; 16]),
            f.root.public_key(),
        );
        assert!(f.repo.retain_action(&wrong_domain, action.clone()).is_err());
        let wrong_project = TrustAnchor::new(
            ProjectId::from_bytes([99; 16]),
            f.anchor.domain(),
            f.root.public_key(),
        );
        assert!(f.repo.register_authority(wrong_project.clone()).is_err());
        assert!(f.repo.retain_action(&wrong_project, action).is_err());
        assert_eq!(
            f.repo
                .db
                .begin_read()
                .unwrap()
                .open_table(ACTIONS)
                .unwrap()
                .len()
                .unwrap(),
            0
        );
    }

    #[test]
    fn failed_control_is_atomic_and_exact_old_control_retry_is_idempotent() {
        let mut f = Fixture::new();
        let enrolled = f.enroll();
        let previous = f.policy.head();
        let record = f.policy.prepare_control(
            ControlChange::Revoke {
                credential: f.user.public_key().credential_id(),
            },
            f.root.public_key().credential_id(),
        );
        let confirmation = record.digest().unwrap();
        let valid = SignedControlRecord::sign_record(record, &mut f.root, confirmation).unwrap();
        let mut forged = valid.clone();
        forged.signature = Signature::from_bytes([0; 64]);
        assert!(f.repo.append_control(&f.anchor, previous, forged).is_err());
        assert_eq!(
            f.repo.register_authority(f.anchor.clone()).unwrap(),
            previous
        );
        assert_eq!(
            f.repo
                .append_control(&f.anchor, previous, valid.clone())
                .unwrap(),
            valid.id().unwrap()
        );
        f.policy.apply(valid).unwrap();
        assert_eq!(
            f.repo
                .append_control(&f.anchor, enrolled.record.previous, enrolled.clone())
                .unwrap(),
            enrolled.id().unwrap()
        );
        assert_eq!(
            f.repo.register_authority(f.anchor.clone()).unwrap(),
            f.policy.head()
        );
        assert_eq!(
            f.repo
                .db
                .begin_read()
                .unwrap()
                .open_table(CONTROLS)
                .unwrap()
                .len()
                .unwrap(),
            2
        );
    }

    #[test]
    fn divergent_control_writers_cannot_create_a_policy_fork() {
        let mut f = Fixture::new();
        f.enroll();
        let expected = f.policy.head();
        let credential = f.user.public_key().credential_id();
        let make = |change, signer: &mut MemorySigner| {
            let record = f
                .policy
                .prepare_control(change, signer.public_key().credential_id());
            let confirmation = record.digest().unwrap();
            SignedControlRecord::sign_record(record, signer, confirmation).unwrap()
        };
        let first = make(ControlChange::Revoke { credential }, &mut f.root);
        let second = make(
            ControlChange::SetPermissions {
                credential,
                permissions: vec![],
            },
            &mut f.root,
        );
        let repo = std::sync::Arc::new(f.repo);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let handles = [first, second].map(|record| {
            let repo = repo.clone();
            let barrier = barrier.clone();
            let anchor = f.anchor.clone();
            std::thread::spawn(move || {
                barrier.wait();
                repo.append_control(&anchor, expected, record)
            })
        });
        barrier.wait();
        let successes = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .filter(Result::is_ok)
            .count();
        assert_eq!(successes, 1);
        assert_eq!(
            repo.db
                .begin_read()
                .unwrap()
                .open_table(CONTROLS)
                .unwrap()
                .len()
                .unwrap(),
            2
        );
        assert_eq!(repo.head("main").unwrap(), None);
    }

    #[test]
    fn new_proposals_reuse_verified_policy_without_replaying_its_history() {
        let mut f = Fixture::new();
        f.enroll();
        let path = f.directory.path().join("repo");
        let actions = (20..40).map(|id| f.action(id)).collect::<Vec<_>>();
        drop(f.repo);
        let repo = Repository::open(path).unwrap();
        for action in actions {
            repo.retain_action(&f.anchor, action).unwrap();
        }
        assert_eq!(repo.authority_cache.lock().unwrap().current_replays, 1);
    }

    #[test]
    fn noncanonical_rows_and_impossible_retention_order_are_rejected() {
        let mut f = Fixture::new();
        f.enroll();
        let action = f.action(12);
        f.repo.retain_action(&f.anchor, action.clone()).unwrap();
        let key = action_key(f.anchor.domain(), action.body.id);
        let mut retained = f
            .repo
            .retained_action(f.anchor.domain(), action.body.id)
            .unwrap();
        retained.retained_policy = f.anchor.head();
        let mut tx = f.repo.db.begin_write().unwrap();
        tx.set_durability(Durability::Immediate).unwrap();
        tx.open_table(ACTIONS)
            .unwrap()
            .insert(
                key.as_slice(),
                serde_json::to_vec(&retained).unwrap().as_slice(),
            )
            .unwrap();
        tx.commit().unwrap();
        assert!(f.repo.retain_action(&f.anchor, action.clone()).is_err());
        let mut tx = f.repo.db.begin_write().unwrap();
        tx.set_durability(Durability::Immediate).unwrap();
        let mut bytes = vec![b' '];
        bytes.extend_from_slice(&serde_json::to_vec(&retained).unwrap());
        tx.open_table(ACTIONS)
            .unwrap()
            .insert(key.as_slice(), bytes.as_slice())
            .unwrap();
        tx.commit().unwrap();
        assert!(
            f.repo
                .retained_action(f.anchor.domain(), action.body.id)
                .is_err()
        );
        assert!(f.repo.retain_action(&f.anchor, action).is_err());
    }

    #[test]
    fn historical_batch_preserves_order_with_linear_control_replay() {
        let mut f = Fixture::new();
        f.enroll();
        let mut checkpoints = vec![f.policy.head()];
        for index in 0..11 {
            let permissions = if index % 2 == 0 {
                vec![Permission::Edit, Permission::Comment]
            } else {
                vec![Permission::Edit]
            };
            f.apply(ControlChange::SetPermissions {
                credential: f.user.public_key().credential_id(),
                permissions,
            });
            checkpoints.push(f.policy.head());
        }
        let mut actions = Vec::new();
        for index in 0..120u64 {
            let mut body = f.action(12).body;
            let mut id = [0; 16];
            id[..8].copy_from_slice(&index.to_be_bytes());
            body.id = ActionId::from_bytes(id);
            body.policy = checkpoints[((index as usize * 7) + 3) % checkpoints.len()];
            actions.push(sign_action(body, &mut f.user, SigningIntent::Routine).unwrap());
        }
        let ids = actions
            .iter()
            .map(|action| action.body.id)
            .collect::<Vec<_>>();
        let (before, controls) = {
            let mut cache = f.repo.authority_cache.lock().unwrap();
            cache.entries.clear();
            (cache.control_applications, f.policy.records().len())
        };
        let receipts = f.repo.retain_actions(&f.anchor, actions.clone()).unwrap();
        assert_eq!(
            receipts
                .iter()
                .map(|receipt| receipt.action)
                .collect::<Vec<_>>(),
            ids
        );
        assert!(receipts.iter().all(|receipt| !receipt.replayed
            && !receipt.shared_admission
            && !receipt.content_closure_verified));
        let applied = f.repo.authority_cache.lock().unwrap().control_applications - before;
        assert_eq!(applied, controls + controls - 1);
        assert_eq!(f.repo.head("main").unwrap(), None);
        let retry = f.repo.retain_actions(&f.anchor, actions).unwrap();
        assert!(retry.iter().all(|receipt| receipt.replayed));
        assert_eq!(
            f.repo
                .db
                .begin_read()
                .unwrap()
                .open_table(ACTIONS)
                .unwrap()
                .len()
                .unwrap(),
            120
        );
    }

    #[test]
    fn invalid_batch_is_atomic_and_does_not_relabel_existing_retries() {
        let mut f = Fixture::new();
        f.enroll();
        let original = f.action(12);
        let first = f.repo.retain_action(&f.anchor, original.clone()).unwrap();
        let valid = f.action(13);
        let mut invalid = f.action(14);
        invalid.signature = Signature::from_bytes([0; 64]);
        assert!(
            f.repo
                .retain_actions(&f.anchor, vec![original.clone(), valid.clone(), invalid])
                .is_err()
        );
        assert!(
            f.repo
                .retained_action(f.anchor.domain(), valid.body.id)
                .is_err()
        );
        assert_eq!(
            f.repo
                .db
                .begin_read()
                .unwrap()
                .open_table(ACTIONS)
                .unwrap()
                .len()
                .unwrap(),
            1
        );
        f.apply(ControlChange::Revoke {
            credential: f.user.public_key().credential_id(),
        });
        let results = f
            .repo
            .retain_actions(&f.anchor, vec![original, valid])
            .unwrap();
        assert!(results[0].replayed);
        assert!(!results[1].replayed);
        assert_eq!(results[0].retained_policy, first.retained_policy);
        assert_eq!(results[1].retained_policy, f.policy.head());
        assert!(results.iter().all(|receipt| matches!(
            receipt.presented_policy_decision,
            PresentedPolicyDecision::Denied { .. }
        )));
    }

    #[test]
    fn batch_limits_duplicates_and_unknown_checkpoints_fail_before_retention() {
        let mut f = Fixture::new();
        f.enroll();
        let action = f.action(12);
        assert!(f.repo.retain_actions(&f.anchor, vec![]).is_err());
        assert!(
            f.repo
                .retain_actions(&f.anchor, vec![action.clone(), action.clone()])
                .is_err()
        );
        assert!(matches!(
            f.repo.retain_actions(
                &f.anchor,
                vec![action.clone(); MAX_AUTHORITY_BATCH_ACTIONS + 1]
            ),
            Err(Error::Limit(_))
        ));
        let mut unknown = f.action(13).body;
        unknown.policy = hash(99);
        let unknown = sign_action(unknown, &mut f.user, SigningIntent::Routine).unwrap();
        assert!(
            f.repo
                .retain_actions(&f.anchor, vec![action.clone(), unknown])
                .is_err()
        );
        // These inputs are intentionally unsigned after mutation: the byte
        // budget must reject them before spending work on signature validation.
        let sources = (0..256u64)
            .map(|index| {
                let mut bytes = [0; 32];
                bytes[..8].copy_from_slice(&index.to_be_bytes());
                ContentId::from_bytes(bytes)
            })
            .collect::<Vec<_>>();
        let large = (0..1000u64)
            .map(|index| {
                let mut action = action.clone();
                let mut id = [0; 16];
                id[..8].copy_from_slice(&index.to_be_bytes());
                action.body.id = ActionId::from_bytes(id);
                action.body.sources = sources.clone();
                action
            })
            .collect::<Vec<_>>();
        assert!(matches!(
            f.repo.retain_actions(&f.anchor, large),
            Err(Error::Limit("authority batch bytes"))
        ));
        assert_eq!(
            f.repo
                .db
                .begin_read()
                .unwrap()
                .open_table(ACTIONS)
                .unwrap()
                .len()
                .unwrap(),
            0
        );
    }

    #[test]
    fn batch_id_reuse_against_existing_evidence_is_rejected_atomically() {
        let mut f = Fixture::new();
        f.enroll();
        let old = f.action(12);
        f.repo.retain_action(&f.anchor, old.clone()).unwrap();
        let valid = f.action(13);
        let mut changed = old.body.clone();
        changed.claimed_timestamp = Some(42);
        let changed = sign_action(changed, &mut f.user, SigningIntent::Routine).unwrap();
        assert!(
            f.repo
                .retain_actions(&f.anchor, vec![valid.clone(), changed])
                .is_err()
        );
        assert!(
            f.repo
                .retained_action(f.anchor.domain(), valid.body.id)
                .is_err()
        );
        assert_eq!(
            f.repo
                .retained_action(f.anchor.domain(), old.body.id)
                .unwrap()
                .action,
            old
        );
    }

    #[test]
    fn exact_control_replay_survives_issuer_revocation_without_new_authority() {
        let mut f = Fixture::new();
        f.apply(ControlChange::Enroll {
            subject: actor(),
            public_key: f.user.public_key(),
            permissions: vec![Permission::Edit, Permission::Administer],
        });
        let node_key = MemorySigner::from_seed([80; 32]).public_key();
        let record = f.policy.prepare_control(
            ControlChange::Enroll {
                subject: Subject::Node(NodeId::from_bytes([81; 16])),
                public_key: node_key,
                permissions: vec![Permission::Compute],
            },
            f.user.public_key().credential_id(),
        );
        let confirmation = record.digest().unwrap();
        let signed = SignedControlRecord::sign_record(record, &mut f.user, confirmation).unwrap();
        f.repo
            .append_control(&f.anchor, f.policy.head(), signed.clone())
            .unwrap();
        f.policy.apply(signed.clone()).unwrap();
        f.apply(ControlChange::Revoke {
            credential: f.user.public_key().credential_id(),
        });
        assert_eq!(
            f.repo
                .append_control(&f.anchor, signed.record.previous, signed.clone())
                .unwrap(),
            signed.id().unwrap()
        );
        let new = f.policy.prepare_control(
            ControlChange::Revoke {
                credential: node_key.credential_id(),
            },
            f.user.public_key().credential_id(),
        );
        let confirmation = new.digest().unwrap();
        let new = SignedControlRecord::sign_record(new, &mut f.user, confirmation).unwrap();
        assert!(
            f.repo
                .append_control(&f.anchor, f.policy.head(), new)
                .is_err()
        );
        assert_eq!(
            f.repo.register_authority(f.anchor.clone()).unwrap(),
            f.policy.head()
        );
    }

    #[test]
    fn authority_cache_eviction_is_bounded_and_preserves_verified_reconstruction() {
        let mut f = Fixture::new();
        f.enroll();
        let action = f.action(12);
        for byte in 90..93 {
            let other = TrustAnchor::new(
                f.anchor.project(),
                DomainId::from_bytes([byte; 16]),
                f.root.public_key(),
            );
            f.repo.register_authority(other).unwrap();
        }
        assert_eq!(
            f.repo.authority_cache.lock().unwrap().entries.len(),
            MAX_CACHED_AUTHORITIES
        );
        f.repo.retain_action(&f.anchor, action).unwrap();
        assert_eq!(
            f.repo.authority_cache.lock().unwrap().entries.len(),
            MAX_CACHED_AUTHORITIES
        );
    }

    #[test]
    fn remembered_tail_rejects_cold_truncation_before_retry_or_new_writes() {
        let mut f = Fixture::new();
        f.enroll();
        let original = f.action(12);
        let pending = f.action(13);
        f.repo.retain_action(&f.anchor, original.clone()).unwrap();
        let revoked = f.apply(ControlChange::Revoke {
            credential: f.user.public_key().credential_id(),
        });
        let remembered = f.policy.head();
        let tx = f.repo.db.begin_write().unwrap();
        tx.open_table(CONTROLS)
            .unwrap()
            .remove(control_key(f.anchor.domain(), revoked.record.sequence).as_slice())
            .unwrap();
        tx.commit().unwrap();
        let path = f.directory.path().join("repo");
        drop(f.repo);
        let repo = Repository::open(path).unwrap();
        assert!(
            repo.retain_action_with_checkpoint(&f.anchor, Some(remembered), original.clone())
                .is_err()
        );
        assert!(
            repo.retain_actions_with_checkpoint(
                &f.anchor,
                Some(remembered),
                vec![original.clone(), pending.clone()]
            )
            .is_err()
        );
        assert!(
            repo.append_control_with_checkpoint(
                &f.anchor,
                Some(remembered),
                revoked.record.previous,
                revoked
            )
            .is_err()
        );
        assert_eq!(
            repo.db
                .begin_read()
                .unwrap()
                .open_table(ACTIONS)
                .unwrap()
                .len()
                .unwrap(),
            1
        );
        assert_eq!(
            repo.db
                .begin_read()
                .unwrap()
                .open_table(CONTROLS)
                .unwrap()
                .len()
                .unwrap(),
            1
        );
        assert!(
            repo.retained_action(f.anchor.domain(), pending.body.id)
                .is_err()
        );
        // Without the independently retained floor, this valid older prefix is
        // inspectable. Its eligibility has only the presented-policy scope.
        let receipts = repo
            .retain_actions(&f.anchor, vec![original, pending])
            .unwrap();
        assert!(receipts.iter().all(|receipt| matches!(
            receipt.presented_policy_decision,
            PresentedPolicyDecision::Eligible { .. }
        )));
        assert!(receipts.iter().all(|receipt| !receipt.shared_admission));
    }

    #[test]
    fn remembered_checkpoint_rejects_valid_competing_policy_fork() {
        let mut f = Fixture::new();
        let enrollment = f.enroll();
        let action = f.action(12);
        f.apply(ControlChange::SetPermissions {
            credential: f.user.public_key().credential_id(),
            permissions: vec![Permission::Edit, Permission::Comment],
        });
        let remembered = f.policy.head();
        let mut fork = PolicyState::new(f.anchor.clone());
        fork.apply(enrollment).unwrap();
        let record = fork.prepare_control(
            ControlChange::SetPermissions {
                credential: f.user.public_key().credential_id(),
                permissions: vec![Permission::Edit, Permission::Import],
            },
            f.root.public_key().credential_id(),
        );
        let confirmation = record.digest().unwrap();
        let alternate =
            SignedControlRecord::sign_record(record, &mut f.root, confirmation).unwrap();
        let alternate_head = fork.apply(alternate.clone()).unwrap();
        let tx = f.repo.db.begin_write().unwrap();
        tx.open_table(CONTROLS)
            .unwrap()
            .insert(
                control_key(f.anchor.domain(), alternate.record.sequence).as_slice(),
                serde_json::to_vec(&alternate).unwrap().as_slice(),
            )
            .unwrap();
        tx.commit().unwrap();
        assert!(
            f.repo
                .retain_action_with_checkpoint(&f.anchor, Some(remembered), action.clone())
                .is_err()
        );
        assert!(
            f.repo
                .retain_actions_with_checkpoint(&f.anchor, Some(remembered), vec![action.clone()])
                .is_err()
        );
        assert!(
            f.repo
                .append_control_with_checkpoint(
                    &f.anchor,
                    Some(remembered),
                    alternate.record.previous,
                    alternate
                )
                .is_err()
        );
        assert_eq!(
            f.repo
                .db
                .begin_read()
                .unwrap()
                .open_table(ACTIONS)
                .unwrap()
                .len()
                .unwrap(),
            0
        );
        let receipt = f.repo.retain_action(&f.anchor, action).unwrap();
        assert_eq!(receipt.presented_policy, alternate_head);
    }

    #[test]
    fn remembered_prefix_allows_newer_controls_and_ordered_proposal_batches() {
        let mut f = Fixture::new();
        f.enroll();
        let remembered = f.policy.head();
        let earlier = f.action(12);
        f.apply(ControlChange::SetPermissions {
            credential: f.user.public_key().credential_id(),
            permissions: vec![Permission::Edit, Permission::Comment],
        });
        let later = f.action(13);
        let record = f.policy.prepare_control(
            ControlChange::SetPermissions {
                credential: f.user.public_key().credential_id(),
                permissions: vec![Permission::Edit],
            },
            f.root.public_key().credential_id(),
        );
        let confirmation = record.digest().unwrap();
        let signed = SignedControlRecord::sign_record(record, &mut f.root, confirmation).unwrap();
        let head = f
            .repo
            .append_control_with_checkpoint(
                &f.anchor,
                Some(remembered),
                f.policy.head(),
                signed.clone(),
            )
            .unwrap();
        assert_eq!(head, f.policy.apply(signed).unwrap());
        let receipts = f
            .repo
            .retain_actions_with_checkpoint(
                &f.anchor,
                Some(remembered),
                vec![later, earlier.clone()],
            )
            .unwrap();
        assert_eq!(receipts[0].action, ActionId::from_bytes([13; 16]));
        assert_eq!(receipts[1].action, earlier.body.id);
        assert!(
            receipts
                .iter()
                .all(|receipt| receipt.presented_policy == head)
        );
        assert!(
            f.repo
                .retain_action_with_checkpoint(&f.anchor, Some(remembered), earlier.clone())
                .unwrap()
                .replayed
        );
        assert!(
            f.repo
                .retain_action_with_checkpoint(&f.anchor, Some(hash(99)), earlier)
                .is_err()
        );
    }

    #[test]
    fn missing_authority_table_is_not_silently_recreated() {
        let f = Fixture::new();
        let tx = f.repo.db.raw_write_for_test().unwrap();
        tx.delete_table(ACTIONS).unwrap();
        tx.commit().unwrap();
        assert!(f.repo.register_authority(f.anchor).is_err());
        assert_eq!(
            f.repo
                .db
                .raw_write_for_test()
                .unwrap()
                .list_tables()
                .unwrap()
                .count(),
            6
        );
    }

    #[test]
    fn independent_checkpoint_set_requires_every_floor_in_one_verified_lineage() {
        let mut f = Fixture::new();
        f.enroll();
        let first = f.policy.head();
        f.apply(ControlChange::SetPermissions {
            credential: f.user.public_key().credential_id(),
            permissions: vec![Permission::Edit, Permission::Comment],
        });
        let second = f.policy.head();
        f.apply(ControlChange::SetPermissions {
            credential: f.user.public_key().credential_id(),
            permissions: vec![Permission::Edit],
        });
        let snapshot = f
            .repo
            .authority_policy_snapshot_with_checkpoints(
                &f.anchor,
                &[first, f.anchor.head(), second],
            )
            .unwrap();
        assert_eq!(snapshot.head(), f.policy.head());
        assert!(
            f.repo
                .authority_policy_snapshot_with_checkpoints(&f.anchor, &[first, hash(254)])
                .is_err()
        );
        assert!(
            f.repo
                .authority_policy_snapshot_with_checkpoints(&f.anchor, &[first; 17])
                .is_err()
        );
        assert_eq!(
            f.repo
                .authority_policy_snapshot(&f.anchor, Some(first))
                .unwrap()
                .head(),
            snapshot.head()
        );
    }

    #[test]
    fn checkpoint_advance_matches_snapshot_without_replaying_warm_history() {
        use crate::identity::trust::{TRUST_PROFILE, TrustEnrollment};
        let mut f = Fixture::new();
        let enrollment = TrustEnrollment {
            profile: TRUST_PROFILE,
            project: f.anchor.project(),
            domain: f.anchor.domain(),
            root: *f.anchor.root(),
        };
        let pin = enrollment
            .confirm(enrollment.fingerprint(), enrollment.digest().unwrap())
            .unwrap();
        let first = f.enroll();
        let first_head = first.id().unwrap();
        let before = f.repo.authority_policy_snapshot(&f.anchor, None).unwrap();
        let expected = pin.advance_verified_policy(&before).unwrap();
        assert_eq!(
            f.repo
                .authority_checkpoint_advance(&pin, &[f.anchor.head(), first_head])
                .unwrap(),
            expected
        );
        let replays = f.repo.authority_cache.lock().unwrap().current_replays;
        for _ in 0..100 {
            assert_eq!(
                f.repo.authority_checkpoint_advance(&pin, &[]).unwrap(),
                expected
            );
        }
        assert_eq!(
            f.repo.authority_cache.lock().unwrap().current_replays,
            replays
        );
        f.apply(ControlChange::SetPermissions {
            credential: f.user.public_key().credential_id(),
            permissions: vec![Permission::Comment],
        });
        let advanced = f
            .repo
            .authority_checkpoint_advance(expected.next(), &[first_head])
            .unwrap();
        assert_eq!(advanced.next().checkpoint().head, f.policy.head());
        assert_eq!(advanced.next().checkpoint().sequence, 2);
        assert_eq!(
            advanced,
            expected
                .next()
                .advance_verified_policy(
                    &f.repo.authority_policy_snapshot(&f.anchor, None).unwrap()
                )
                .unwrap()
        );
    }

    #[test]
    fn checkpoint_advance_rejects_missing_floors_foreign_roots_and_wrong_sequence() {
        use crate::identity::trust::{TRUST_PROFILE, TrustEnrollment, TrustPin};
        let mut f = Fixture::new();
        let enrollment = TrustEnrollment {
            profile: TRUST_PROFILE,
            project: f.anchor.project(),
            domain: f.anchor.domain(),
            root: *f.anchor.root(),
        };
        let pin = enrollment
            .confirm(enrollment.fingerprint(), enrollment.digest().unwrap())
            .unwrap();
        f.enroll();
        assert!(
            f.repo
                .authority_checkpoint_advance(&pin, &[hash(99)])
                .is_err()
        );
        assert!(matches!(
            f.repo.authority_checkpoint_advance(&pin, &[hash(99); 17]),
            Err(Error::Limit(_))
        ));
        let mut record = f
            .repo
            .authority_checkpoint_advance(&pin, &[])
            .unwrap()
            .next()
            .record()
            .clone();
        record.checkpoint.sequence = 2;
        let invalid = TrustPin::restore_trusted_local_record(record).unwrap();
        assert!(f.repo.authority_checkpoint_advance(&invalid, &[]).is_err());
        for proposed in [
            TrustEnrollment {
                root: MemorySigner::from_seed([88; 32]).public_key(),
                ..enrollment.clone()
            },
            TrustEnrollment {
                project: ProjectId::from_bytes([88; 16]),
                ..enrollment.clone()
            },
            TrustEnrollment {
                domain: DomainId::from_bytes([88; 16]),
                ..enrollment
            },
        ] {
            let invalid = proposed
                .confirm(proposed.fingerprint(), proposed.digest().unwrap())
                .unwrap();
            assert!(f.repo.authority_checkpoint_advance(&invalid, &[]).is_err());
        }
    }

    #[test]
    fn declaration_inventory_is_bounded_untrusted_and_does_not_change_backup() {
        let f = Fixture::new();
        let mut before = Vec::new();
        f.repo
            .write_backup(&mut before, crate::MaintenanceLimits::default())
            .unwrap();
        assert_eq!(
            f.repo.profile().unwrap(),
            crate::RepositoryProfile::AuthorityJournal
        );
        assert_eq!(
            f.repo.authority_declarations().unwrap(),
            vec![f.anchor.clone()]
        );
        let mut after = Vec::new();
        f.repo
            .write_backup(&mut after, crate::MaintenanceLimits::default())
            .unwrap();
        assert_eq!(before, after);
        let tx = f.repo.db.begin_write().unwrap();
        tx.open_table(ANCHORS)
            .unwrap()
            .insert(f.anchor.domain().as_bytes().as_slice(), &[0u8; 32][..])
            .unwrap();
        tx.commit().unwrap();
        assert!(f.repo.authority_declarations().is_err());
    }

    #[test]
    fn declaration_lookup_rejects_malformed_domains_and_unknown_profiles() {
        let f = Fixture::new();
        let tx = f.repo.db.raw_write_for_test().unwrap();
        tx.open_table(ANCHORS)
            .unwrap()
            .insert(&[9u8; 15][..], f.anchor.root().as_bytes().as_slice())
            .unwrap();
        tx.commit().unwrap();
        assert!(f.repo.authority_declarations().is_err());
        let tx = f.repo.db.raw_write_for_test().unwrap();
        tx.open_table(META)
            .unwrap()
            .insert("format", &b"unknown-profile"[..])
            .unwrap();
        tx.commit().unwrap();
        assert!(f.repo.profile().is_err());
        assert!(f.repo.authority_declarations().is_err());
    }
}
