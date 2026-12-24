// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded structural verification of retained public authority evidence.
//!
//! Declared roots are data, not independently pinned trust. Successful inspection
//! proves internal signatures and chronology, not current shared authorization.
use crate::{
    DomainId, Error, MaintenanceLimits, ProjectId, Result,
    authority_store::{ACTIONS, ANCHORS, CONTROLS, decode_control, decode_retained},
    identity::{
        action::verify_action,
        crypto::PublicKey,
        policy::{PolicyState, TrustAnchor},
    },
};
use redb::{
    Database, Durability, ReadTransaction, ReadableTable, ReadableTableMetadata, TableDefinition,
    TableHandle,
};
use serde::Serialize;
use std::time::Instant;

const PENDING: TableDefinition<&[u8], u8> = TableDefinition::new("authority_pending");
const VERIFIED: TableDefinition<&[u8], &[u8]> = TableDefinition::new("authority_verified");

/// Internal consistency relative to stored declarations; never a trust receipt.
#[derive(Clone, Debug, Default, Serialize)]
pub struct AuthorityVerificationReport {
    pub authorities: u64,
    pub controls: u64,
    pub actions: u64,
    pub project_credentials: u64,
    pub enrollment_challenges: u64,
    /// Subset of `bytes` occupied by the two lifecycle indexes.
    pub credential_bytes: u64,
    /// Exact stored keys and values, excluding temporary inspection indexes.
    pub bytes: u64,
}

#[derive(Default)]
struct WorkCounts {
    controls: u64,
    signatures: u64,
    retained: u64,
    realized: u64,
}

fn integrity(message: impl Into<String>) -> Error {
    Error::Integrity(message.into())
}

fn account(
    report: &mut AuthorityVerificationReport,
    key: &[u8],
    value: &[u8],
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<()> {
    limits.deadline(start)?;
    if value.len() as u64 > limits.max_object_bytes {
        return Err(Error::Limit("authority value bytes"));
    }
    report.bytes = report
        .bytes
        .checked_add(key.len() as u64)
        .and_then(|total| total.checked_add(value.len() as u64))
        .ok_or(Error::Limit("authority aggregate bytes"))?;
    if report.bytes > limits.max_bytes {
        return Err(Error::Limit("authority aggregate bytes"));
    }
    limits.counts(
        report
            .controls
            .checked_add(report.actions)
            .and_then(|n| n.checked_add(report.project_credentials))
            .ok_or(Error::Limit("authority record count"))?,
        report.authorities,
        report
            .actions
            .checked_add(report.enrollment_challenges)
            .ok_or(Error::Limit("authority transaction count"))?,
    )
}

fn domain_from_key(key: &[u8], expected: usize) -> Result<DomainId> {
    if key.len() != expected {
        return Err(integrity("invalid authority journal key length"));
    }
    Ok(DomainId::from_bytes(
        key[..16].try_into().expect("length checked"),
    ))
}

fn pending_key(
    domain: DomainId,
    head: crate::ContentId,
    action: crate::ActionId,
    kind: u8,
) -> [u8; 65] {
    let mut key = [0; 65];
    key[..16].copy_from_slice(domain.as_bytes());
    key[16..48].copy_from_slice(head.as_bytes());
    key[48..64].copy_from_slice(action.as_bytes());
    key[64] = kind;
    key
}

struct Checkpoints<'a> {
    actions: redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
    pending: redb::Table<'a, &'static [u8], u8>,
    verified: redb::Table<'a, &'static [u8], &'static [u8]>,
    realizations: Option<redb::ReadOnlyTable<&'static [u8], &'static [u8]>>,
    limits: MaintenanceLimits,
    start: Instant,
    work: WorkCounts,
}

impl Checkpoints<'_> {
    fn inspect(&mut self, policy: &PolicyState) -> Result<()> {
        let mut lower = [0; 65];
        lower[..16].copy_from_slice(policy.domain().as_bytes());
        lower[16..48].copy_from_slice(policy.head().as_bytes());
        let mut upper = lower;
        upper[48..].fill(0xff);
        loop {
            self.limits.deadline(self.start)?;
            // Copy one fixed-size key, then release the iterator before removal.
            // A checkpoint shared by millions of proposals does not become a
            // million-entry in-memory collection.
            let next = self
                .pending
                .range(lower.as_slice()..=upper.as_slice())?
                .next()
                .transpose()?
                .map(|(key, _)| <[u8; 65]>::try_from(key.value()).expect("generated scratch key"));
            let Some(key) = next else { break };
            let mut action_key = [0; 32];
            action_key[..16].copy_from_slice(&key[..16]);
            action_key[16..].copy_from_slice(&key[48..64]);
            match key[64] {
                0 => {
                    let bytes = self
                        .actions
                        .get(action_key.as_slice())?
                        .ok_or_else(|| integrity("missing queued authority action"))?;
                    let retained = decode_retained(bytes.value())?;
                    verify_action(&retained.action, policy).map_err(|error| {
                        integrity(format!("invalid retained action attribution: {error}"))
                    })?;
                    let mut marker = vec![0];
                    marker.extend_from_slice(&(policy.records().len() as u64).to_be_bytes());
                    self.verified
                        .insert(action_key.as_slice(), marker.as_slice())?;
                    self.work.signatures += 1;
                }
                1 => {
                    let row = self.verified.get(action_key.as_slice())?.ok_or_else(|| {
                        integrity("retained policy precedes the action signing checkpoint")
                    })?;
                    let marker = row.value();
                    if marker.len() != 9
                        || marker[0] != 0
                        || u64::from_be_bytes(marker[1..].try_into().expect("length checked"))
                            > policy.records().len() as u64
                    {
                        return Err(integrity(
                            "retained policy precedes the action signing checkpoint",
                        ));
                    }
                    drop(row);
                    let realized = self
                        .realizations
                        .as_ref()
                        .map(|table| table.get(action_key.as_slice()))
                        .transpose()?
                        .flatten()
                        .is_some();
                    if realized {
                        let mut marker = vec![1];
                        marker.extend_from_slice(&(policy.records().len() as u64).to_be_bytes());
                        self.verified
                            .insert(action_key.as_slice(), marker.as_slice())?;
                    } else {
                        self.verified.remove(action_key.as_slice())?;
                    }
                    self.work.retained += 1;
                }
                2 => {
                    let row = self.verified.get(action_key.as_slice())?.ok_or_else(|| {
                        integrity("realization policy precedes retention or signing checkpoint")
                    })?;
                    let marker = row.value();
                    if marker.len() != 9
                        || marker[0] != 1
                        || u64::from_be_bytes(marker[1..].try_into().expect("length checked"))
                            > policy.records().len() as u64
                    {
                        return Err(integrity(
                            "realization policy precedes retention or signing checkpoint",
                        ));
                    }
                    drop(row);
                    let row = self
                        .actions
                        .get(action_key.as_slice())?
                        .ok_or_else(|| integrity("realization has no retained action"))?;
                    let retained = decode_retained(row.value())?;
                    if !matches!(
                        retained.action.body.operation,
                        crate::identity::action::Operation::Edit(_)
                    ) {
                        return Err(integrity("realization requires an edit action"));
                    }
                    policy
                        .authorize(
                            retained.action.body.credential,
                            retained.action.body.actor,
                            retained.action.body.operation.permission(),
                        )
                        .map_err(|error| {
                            integrity(format!(
                                "realization was not authorized at its policy checkpoint: {error}"
                            ))
                        })?;
                    crate::identity::action::require_realization_device(&retained.action, policy)
                        .map_err(|error| integrity(format!("post-activation realization: {error}")))?;
                    self.verified.remove(action_key.as_slice())?;
                    self.work.realized += 1;
                }
                _ => return Err(integrity("invalid scratch checkpoint kind")),
            }
            self.pending.remove(key.as_slice())?;
        }
        Ok(())
    }
}

pub(crate) fn verify_authority_journal(
    tx: &ReadTransaction,
    project: ProjectId,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<AuthorityVerificationReport> {
    verify_inner(tx, project, limits, start).map(|(report, _)| report)
}

#[cfg(test)]
pub(crate) fn verification_work_counts(
    tx: &ReadTransaction,
    project: ProjectId,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<(u64, u64, u64, u64)> {
    verify_inner(tx, project, limits, start)
        .map(|(_, work)| (work.controls, work.signatures, work.retained, work.realized))
}

fn verify_inner(
    tx: &ReadTransaction,
    project: ProjectId,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<(AuthorityVerificationReport, WorkCounts)> {
    limits.deadline(start)?;
    let present = [ANCHORS.name(), CONTROLS.name(), ACTIONS.name()]
        .map(|name| {
            tx.list_tables()
                .map(|mut tables| tables.any(|table| table.name() == name))
        })
        .into_iter()
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if present.iter().all(|value| !value) {
        return Ok((
            AuthorityVerificationReport::default(),
            WorkCounts::default(),
        ));
    }
    if present.iter().any(|value| !value) {
        return Err(integrity("incomplete authority journal table set"));
    }
    let anchors = tx.open_table(ANCHORS)?;
    let controls = tx.open_table(CONTROLS)?;
    let actions = tx.open_table(ACTIONS)?;
    let lifecycle = crate::schema::read_profile(tx)?.has_credential_lifecycle();
    let mut report = AuthorityVerificationReport {
        project_credentials: if lifecycle {
            tx.open_table(crate::credential_store::PROJECT_CREDENTIALS)?
                .len()?
        } else {
            0
        },
        enrollment_challenges: if lifecycle {
            tx.open_table(crate::credential_store::ENROLLMENT_CHALLENGES)?
                .len()?
        } else {
            0
        },
        credential_bytes: 0,
        authorities: anchors.len()?,
        controls: controls.len()?,
        actions: actions.len()?,
        bytes: 0,
    };
    limits.counts(
        report
            .controls
            .checked_add(report.actions)
            .and_then(|n| n.checked_add(report.project_credentials))
            .ok_or(Error::Limit("authority record count"))?,
        report.authorities,
        report
            .actions
            .checked_add(report.enrollment_challenges)
            .ok_or(Error::Limit("authority transaction count"))?,
    )?;
    if (report.controls != 0 || report.actions != 0) && limits.max_pending_work == 0 {
        return Err(Error::Limit("authority inspection pending work"));
    }
    // Validate all domains and record keys globally, so malformed or orphaned
    // rows cannot escape the subsequent per-domain prefix scans.
    for entry in anchors.iter()? {
        let (key, value) = entry?;
        account(&mut report, key.value(), value.value(), limits, start)?;
        domain_from_key(key.value(), 16)?;
        let raw: [u8; 32] = value
            .value()
            .try_into()
            .map_err(|_| integrity("invalid declared authority public key length"))?;
        PublicKey::from_bytes(raw)
            .map_err(|error| integrity(format!("invalid declared authority key: {error}")))?;
    }
    for entry in controls.iter()? {
        let (key, value) = entry?;
        account(&mut report, key.value(), value.value(), limits, start)?;
        let domain = domain_from_key(key.value(), 24)?;
        if anchors.get(domain.as_bytes().as_slice())?.is_none() {
            return Err(integrity("orphan authority control domain"));
        }
    }
    let file = tempfile::tempfile()?;
    let scratch = Database::builder()
        .set_cache_size(16 * 1024 * 1024)
        .create_file(file)?;
    let mut scratch_tx = scratch.begin_write()?;
    scratch_tx.set_durability(Durability::None)?;
    let mut credentials = if lifecycle {
        Some(crate::credential_verification::CredentialInspection::new(
            tx,
            &scratch_tx,
        )?)
    } else {
        None
    };
    let mut checkpoints = Checkpoints {
        actions,
        pending: scratch_tx.open_table(PENDING)?,
        verified: scratch_tx.open_table(VERIFIED)?,
        realizations: if tx
            .list_tables()?
            .any(|table| table.name() == crate::realization_store::EDIT_REALIZATIONS.name())
        {
            Some(tx.open_table(crate::realization_store::EDIT_REALIZATIONS)?)
        } else {
            None
        },
        limits,
        start,
        work: WorkCounts::default(),
    };
    for entry in checkpoints.actions.iter()? {
        let (key, value) = entry?;
        account(&mut report, key.value(), value.value(), limits, start)?;
        let domain = domain_from_key(key.value(), 32)?;
        if anchors.get(domain.as_bytes().as_slice())?.is_none() {
            return Err(integrity("orphan authority action domain"));
        }
        let retained = decode_retained(value.value())?;
        if retained.action.body.project != project
            || retained.action.body.domain != domain
            || retained.action.body.id.as_bytes().as_slice() != &key.value()[16..]
        {
            return Err(integrity(
                "retained authority action key or project mismatch",
            ));
        }
        // The profile's own bounded provenance and canonical shape are checked
        // before work is queued, independent of checkpoint availability.
        retained
            .action
            .body
            .validate()
            .map_err(|error| integrity(format!("invalid retained action shape: {error}")))?;
        let signing = pending_key(
            domain,
            retained.action.body.policy,
            retained.action.body.id,
            0,
        );
        let retained_at = pending_key(domain, retained.retained_policy, retained.action.body.id, 1);
        checkpoints.pending.insert(signing.as_slice(), 0)?;
        checkpoints.pending.insert(retained_at.as_slice(), 0)?;
    }
    let mut realized_count = 0u64;
    if let Some(table) = &checkpoints.realizations {
        if table.len()? > report.actions {
            return Err(integrity("more realizations than retained actions"));
        }
        for entry in table.iter()? {
            limits.deadline(start)?;
            let (key, value) = entry?;
            let domain = domain_from_key(key.value(), 32)?;
            if anchors.get(domain.as_bytes().as_slice())?.is_none() {
                return Err(integrity("orphan realization authority domain"));
            }
            let realization = crate::realization_verification::decode_realization(value.value())?;
            let action =
                crate::ActionId::from_bytes(key.value()[16..].try_into().expect("length checked"));
            let queued = pending_key(domain, realization.realized_policy, action, 2);
            checkpoints.pending.insert(queued.as_slice(), 0)?;
            realized_count += 1;
        }
    }
    for entry in anchors.iter()? {
        limits.deadline(start)?;
        let (key, value) = entry?;
        let domain = domain_from_key(key.value(), 16)?;
        let raw = value
            .value()
            .try_into()
            .map_err(|_| integrity("invalid declared authority key length"))?;
        let public_key = PublicKey::from_bytes(raw)
            .map_err(|error| integrity(format!("invalid declared authority key: {error}")))?;
        if let Some(inspection) = &mut credentials {
            inspection.root(public_key)?;
        }
        let mut policy = PolicyState::new(TrustAnchor::new(project, domain, public_key));
        checkpoints.inspect(&policy)?;
        let mut lower = [0; 24];
        lower[..16].copy_from_slice(domain.as_bytes());
        let mut upper = lower;
        upper[16..].fill(0xff);
        for entry in controls.range(lower.as_slice()..=upper.as_slice())? {
            limits.deadline(start)?;
            let (key, value) = entry?;
            let record = decode_control(value.value())?;
            let sequence = u64::from_be_bytes(
                key.value()[16..24]
                    .try_into()
                    .expect("validated control key"),
            );
            if record.record.domain != domain || record.record.sequence != sequence {
                return Err(integrity("authority control key mismatch"));
            }
            if !lifecycle && record.record.change.requires_credential_profile() {
                return Err(integrity(
                    "credential lifecycle control requires the lifecycle repository profile",
                ));
            }
            policy.apply(record).map_err(|error| {
                integrity(format!("invalid authority control history: {error}"))
            })?;
            if let Some(inspection) = &mut credentials {
                inspection.control(
                    policy.records().last().expect("applied control"),
                    policy.head(),
                )?;
            }
            checkpoints.work.controls += 1;
            checkpoints.inspect(&policy)?;
        }
        if lifecycle && !policy.credential_proofs_required() {
            return Err(integrity(
                "lifecycle authority lacks its signed proof requirement",
            ));
        }
    }
    if let Some(inspection) = &credentials {
        let remaining = MaintenanceLimits {
            max_bytes: limits
                .max_bytes
                .checked_sub(report.bytes)
                .ok_or(Error::Limit("authority aggregate bytes"))?,
            ..limits
        };
        report.credential_bytes = inspection.finish(remaining, start)?;
        report.bytes = report
            .bytes
            .checked_add(report.credential_bytes)
            .ok_or(Error::Limit("authority aggregate bytes"))?;
    }
    if !checkpoints.pending.is_empty()? || !checkpoints.verified.is_empty()? {
        return Err(integrity(
            "missing signing or retained authority policy checkpoint",
        ));
    }
    if checkpoints.work.controls != report.controls
        || checkpoints.work.signatures != report.actions
        || checkpoints.work.retained != report.actions
        || checkpoints.work.realized != realized_count
    {
        return Err(integrity(
            "authority inspection did not process every retained event",
        ));
    }
    limits.deadline(start)?;
    Ok((report, checkpoints.work))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ActionId, BranchId, ContentId, NodeId, SessionId, UserId,
        authority_store::RetainedAction,
        identity::{
            action::{ActionBody, EditIntent, Operation, SigningIntent, sign_action},
            crypto::{MemorySigner, Signature, Signer},
            policy::{ControlChange, Permission, SignedControlRecord, Subject},
        },
    };
    use redb::ReadableDatabase;
    use std::time::Duration;

    struct Fixture {
        db: Database,
        _directory: tempfile::TempDir,
        project: ProjectId,
        domain: DomainId,
        root: MemorySigner,
        user: MemorySigner,
        policy: PolicyState,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::TempDir::new().unwrap();
            let db = Database::create(directory.path().join("journal.redb")).unwrap();
            let project = ProjectId::from_bytes([1; 16]);
            let domain = DomainId::from_bytes([2; 16]);
            let root = MemorySigner::from_seed([3; 32]);
            let user = MemorySigner::from_seed([4; 32]);
            let policy = PolicyState::new(TrustAnchor::new(project, domain, root.public_key()));
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::repository::META)
                .unwrap()
                .insert("format", crate::repository::FORMAT_V2)
                .unwrap();
            tx.open_table(crate::repository::META)
                .unwrap()
                .insert("project", project.as_bytes().as_slice())
                .unwrap();
            tx.open_table(crate::repository::OBJECTS).unwrap();
            tx.open_table(crate::repository::REFS).unwrap();
            tx.open_table(crate::repository::TRANSACTIONS).unwrap();
            tx.open_table(ANCHORS)
                .unwrap()
                .insert(
                    domain.as_bytes().as_slice(),
                    root.public_key().as_bytes().as_slice(),
                )
                .unwrap();
            tx.open_table(CONTROLS).unwrap();
            tx.open_table(ACTIONS).unwrap();
            tx.commit().unwrap();
            Self {
                _directory: directory,
                db,
                project,
                domain,
                root,
                user,
                policy,
            }
        }

        fn raw(&self, table: TableDefinition<&[u8], &[u8]>, key: &[u8], value: &[u8]) {
            let tx = self.db.begin_write().unwrap();
            tx.open_table(table).unwrap().insert(key, value).unwrap();
            tx.commit().unwrap();
        }

        fn control(&mut self, change: ControlChange) -> SignedControlRecord {
            let record = self
                .policy
                .prepare_control(change, self.root.public_key().credential_id());
            let confirmation = record.digest().unwrap();
            let signed =
                SignedControlRecord::sign_record(record, &mut self.root, confirmation).unwrap();
            self.policy.apply(signed.clone()).unwrap();
            let mut key = self.domain.as_bytes().to_vec();
            key.extend_from_slice(&signed.record.sequence.to_be_bytes());
            self.raw(CONTROLS, &key, &serde_json::to_vec(&signed).unwrap());
            signed
        }

        fn enroll(&mut self) {
            self.control(ControlChange::Enroll {
                subject: Subject::User(UserId::from_bytes([5; 16])),
                public_key: self.user.public_key(),
                permissions: vec![Permission::Edit],
            });
        }

        fn action(&mut self, id: u128) -> RetainedAction {
            let body = ActionBody {
                version: 1,
                profile: 1,
                project: self.project,
                domain: self.domain,
                id: ActionId::from_bytes(id.to_be_bytes()),
                actor: Subject::User(UserId::from_bytes([5; 16])),
                credential: self.user.public_key().credential_id(),
                node: NodeId::from_bytes([6; 16]),
                session: SessionId::from_bytes([7; 16]),
                policy: self.policy.head(),
                claimed_timestamp: None,
                sources: vec![],
                operation: Operation::Edit(EditIntent {
                    branch: BranchId::from_bytes([8; 16]),
                    observed_base: ContentId::hash(b"base"),
                    read_set: ContentId::hash(b"reads"),
                    change_set: ContentId::hash(b"changes"),
                    resource_root: ContentId::hash(b"resources"),
                }),
            };
            RetainedAction {
                action: sign_action(body, &mut self.user, SigningIntent::Routine).unwrap(),
                retained_policy: self.policy.head(),
            }
        }

        fn retain(&self, retained: &RetainedAction) {
            let mut key = self.domain.as_bytes().to_vec();
            key.extend_from_slice(retained.action.body.id.as_bytes());
            self.raw(ACTIONS, &key, &serde_json::to_vec(retained).unwrap());
        }

        fn inspect(
            &self,
            limits: MaintenanceLimits,
        ) -> Result<(AuthorityVerificationReport, WorkCounts)> {
            verify_inner(&self.db.begin_read()?, self.project, limits, Instant::now())
        }

        fn error(&self) -> String {
            self.inspect(MaintenanceLimits::default())
                .err()
                .unwrap()
                .to_string()
        }
    }

    #[test]
    fn declared_roots_and_later_revocation_do_not_erase_signed_history() {
        let mut f = Fixture::new();
        f.enroll();
        let mut action = f.action(1);
        f.control(ControlChange::Revoke {
            credential: f.user.public_key().credential_id(),
        });
        // Denial at this later checkpoint is valid retained evidence. Inspection
        // checks historical attribution and chronology, never grants admission.
        action.retained_policy = f.policy.head();
        f.retain(&action);
        let (report, work) = f.inspect(MaintenanceLimits::default()).unwrap();
        assert_eq!(
            (report.authorities, report.controls, report.actions),
            (1, 2, 1)
        );
        assert_eq!((work.controls, work.signatures, work.retained), (2, 1, 1));
        assert!(report.bytes > 0);
    }

    #[test]
    fn invalid_action_signature_and_key_correspondence_fail() {
        let mut f = Fixture::new();
        f.enroll();
        let mut action = f.action(1);
        action.action.signature = Signature::from_bytes([0; 64]);
        f.retain(&action);
        assert!(f.error().contains("attribution"));

        let mut f = Fixture::new();
        f.enroll();
        let action = f.action(1);
        let mut wrong_key = f.domain.as_bytes().to_vec();
        wrong_key.extend_from_slice(ActionId::from_bytes(2u128.to_be_bytes()).as_bytes());
        f.raw(ACTIONS, &wrong_key, &serde_json::to_vec(&action).unwrap());
        assert!(f.error().contains("key or project mismatch"));
    }

    #[test]
    fn missing_and_earlier_retention_checkpoints_fail() {
        let mut f = Fixture::new();
        let before_enrollment = f.policy.head();
        f.enroll();
        let mut action = f.action(1);
        action.retained_policy = before_enrollment;
        f.retain(&action);
        assert!(f.error().contains("precedes"));

        action.retained_policy = ContentId::hash(b"missing checkpoint");
        f.retain(&action);
        assert!(f.error().contains("missing signing or retained"));

        action.action.body.policy = ContentId::hash(b"missing signing checkpoint");
        action.retained_policy = f.policy.head();
        f.retain(&action);
        assert!(
            f.error().contains("precedes") || f.error().contains("missing signing or retained")
        );
    }

    #[test]
    fn unverifiable_control_tail_and_wrong_sequence_key_fail() {
        let mut f = Fixture::new();
        f.enroll();
        let action = f.action(1);
        f.retain(&action);
        let mut tail = f.control(ControlChange::SetPermissions {
            credential: f.user.public_key().credential_id(),
            permissions: vec![],
        });
        tail.signature = Signature::from_bytes([0; 64]);
        let mut key = f.domain.as_bytes().to_vec();
        key.extend_from_slice(&tail.record.sequence.to_be_bytes());
        f.raw(CONTROLS, &key, &serde_json::to_vec(&tail).unwrap());
        assert!(f.error().contains("control history"));

        let mut f = Fixture::new();
        let record = f.control(ControlChange::Enroll {
            subject: Subject::User(UserId::from_bytes([5; 16])),
            public_key: f.user.public_key(),
            permissions: vec![Permission::Edit],
        });
        let mut wrong_key = f.domain.as_bytes().to_vec();
        wrong_key.extend_from_slice(&9u64.to_be_bytes());
        f.raw(CONTROLS, &wrong_key, &serde_json::to_vec(&record).unwrap());
        assert!(f.error().contains("control key mismatch"));
    }

    #[test]
    fn orphan_domains_malformed_keys_and_weak_declared_roots_fail() {
        let f = Fixture::new();
        let mut orphan = [9; 24];
        orphan[16..].copy_from_slice(&1u64.to_be_bytes());
        f.raw(CONTROLS, &orphan, b"{}");
        assert!(f.error().contains("orphan authority control"));

        let f = Fixture::new();
        f.raw(ACTIONS, &[0; 31], b"{}");
        assert!(f.error().contains("key length"));

        let f = Fixture::new();
        f.raw(ANCHORS, f.domain.as_bytes(), &[0; 32]);
        assert!(f.error().contains("declared authority key"));
    }

    #[test]
    fn noncanonical_transport_and_individual_value_limits_fail() {
        let mut f = Fixture::new();
        f.enroll();
        let action = f.action(1);
        let mut key = f.domain.as_bytes().to_vec();
        key.extend_from_slice(action.action.body.id.as_bytes());
        let mut bytes = b" ".to_vec();
        bytes.extend_from_slice(&serde_json::to_vec(&action).unwrap());
        f.raw(ACTIONS, &key, &bytes);
        assert!(f.inspect(MaintenanceLimits::default()).is_err());
        assert!(matches!(
            f.inspect(MaintenanceLimits {
                max_object_bytes: 32,
                ..MaintenanceLimits::default()
            }),
            Err(Error::Limit(_))
        ));
    }

    #[test]
    fn aggregate_counts_bytes_deadline_and_pending_budget_are_enforced() {
        let mut f = Fixture::new();
        f.enroll();
        let action = f.action(1);
        f.retain(&action);
        for limits in [
            MaintenanceLimits {
                max_branches: 0,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_objects: 1,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_transactions: 0,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_bytes: 47,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_duration: Duration::ZERO,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_pending_work: 0,
                ..MaintenanceLimits::default()
            },
        ] {
            assert!(matches!(f.inspect(limits), Err(Error::Limit(_))));
        }
    }

    #[test]
    fn shared_long_control_history_is_replayed_once_not_per_action() {
        let mut f = Fixture::new();
        f.enroll();
        for _ in 1..32 {
            f.control(ControlChange::SetPermissions {
                credential: f.user.public_key().credential_id(),
                permissions: vec![Permission::Edit],
            });
        }
        for id in 0..64 {
            let action = f.action(id);
            f.retain(&action);
        }
        let (report, work) = f
            .inspect(MaintenanceLimits {
                max_pending_work: 1,
                ..MaintenanceLimits::default()
            })
            .unwrap();
        assert_eq!((report.controls, report.actions), (32, 64));
        assert_eq!(
            (work.controls, work.signatures, work.retained),
            (32, 64, 64)
        );
    }

    #[test]
    fn absent_old_journal_is_empty_but_partial_table_set_is_rejected() {
        let directory = tempfile::TempDir::new().unwrap();
        let db = Database::create(directory.path().join("old.redb")).unwrap();
        let project = ProjectId::from_bytes([1; 16]);
        let report = verify_authority_journal(
            &db.begin_read().unwrap(),
            project,
            MaintenanceLimits::default(),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            (
                report.authorities,
                report.controls,
                report.actions,
                report.bytes
            ),
            (0, 0, 0, 0)
        );
        let tx = db.begin_write().unwrap();
        tx.open_table(ANCHORS).unwrap();
        tx.commit().unwrap();
        assert!(
            verify_authority_journal(
                &db.begin_read().unwrap(),
                project,
                MaintenanceLimits::default(),
                Instant::now()
            )
            .is_err()
        );
    }
}
