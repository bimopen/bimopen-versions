// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Policy-aware publication of a privately reconstructed prepared transition.
//!
//! Source storage remains quarantined. Learning public policy evidence is
//! monotonic even when candidate publication or pending-operation matching fails.
use crate::{
    CompletionReceipt, PendingIntent, PendingPolicyOperation, StoreGuard, TrustStore,
    repository::{CoordinatedError, RepositoryWriteStatus},
};
use bimv_core::{
    ContentId, PreparedRecoveryReport, PreparedStorageRecovery, Repository, RepositoryProfile,
    identity::{
        policy::{PolicyState, SignedControlRecord},
        trust::{TrustPin, VerifiedCheckpointAdvance},
    },
};
use redb::ReadableTable;
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};

type Result<T> = std::result::Result<T, CoordinatedError>;

#[derive(Debug, Serialize)]
pub struct StorageRecoveryReceipt {
    pub recovery: PreparedRecoveryReport,
    pub policy_operation: Option<CompletionReceipt>,
    pub independent_policy_verified: bool,
    pub shared_admission: bool,
}
fn invalid(message: &'static str) -> CoordinatedError {
    crate::Error::Invalid(message).into()
}
fn contextual(
    mut error: CoordinatedError,
    pending: Option<&PendingIntent>,
    status: RepositoryWriteStatus,
) -> CoordinatedError {
    error.operation = pending.map(|intent| intent.id);
    error.pending_recovery = pending.is_some();
    error.repository_write = status;
    error
}

impl StoreGuard {
    /// Internal recovery-only learning. The same project barrier remains intact;
    /// an observed domain need not be the domain of the retained operation.
    fn learn_storage_policy(
        &self,
        pending: Option<&PendingIntent>,
        verified: &VerifiedCheckpointAdvance,
    ) -> crate::Result<TrustPin> {
        let Some(pending) = pending else {
            return self.advance(verified);
        };
        self.check_health()?;
        let prior = verified.prior();
        if prior.project() != pending.operation.project() {
            return Err(crate::Error::Conflict);
        }
        let mut tx = self.db.begin_write().map_err(crate::storage)?;
        tx.set_durability(redb::Durability::Immediate)
            .map_err(crate::storage)?;
        tx.set_two_phase_commit(true);
        {
            let table = tx.open_table(crate::PENDING).map_err(crate::storage)?;
            let row = table
                .get(prior.project().as_bytes().as_slice())
                .map_err(crate::storage)?
                .ok_or(crate::Error::Conflict)?;
            if crate::decode_pending(prior.project(), row.value())? != *pending {
                return Err(crate::Error::Conflict);
            }
        }
        {
            let mut pins = tx.open_table(crate::PINS).map_err(crate::storage)?;
            let current = crate::load_pin(&pins, prior.project(), prior.domain())?;
            if current == *verified.next() {
                return Ok(current);
            }
            crate::compare_pin(&pins, prior)?;
            crate::save_pin(&mut pins, verified.next())?;
        }
        crate::bump(&tx)?;
        self.commit(
            tx,
            vec![crate::witness::RowKey::Pin(prior.project(), prior.domain())],
        )?;
        Ok(verified.next().clone())
    }
}

fn require_disjoint(store: &Path, source: &Path, destination: &Path) -> Result<()> {
    let store = std::fs::canonicalize(store).map_err(crate::Error::from)?;
    let source = std::fs::canonicalize(source).map_err(crate::Error::from)?;
    let destination = match std::fs::symlink_metadata(destination) {
        Ok(_) => std::fs::canonicalize(destination).map_err(crate::Error::from)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = destination
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let name = destination
                .file_name()
                .ok_or_else(|| invalid("invalid recovery destination"))?;
            std::fs::canonicalize(parent)
                .map_err(crate::Error::from)?
                .join(name)
        }
        Err(error) => return Err(crate::Error::from(error).into()),
    };
    if source.starts_with(&destination) || destination.starts_with(&source) {
        return Err(invalid("source and recovery destination must be disjoint"));
    }
    if [source, destination]
        .iter()
        .any(|repository| store.starts_with(repository) || repository.starts_with(&store))
    {
        return Err(invalid(
            "host trust storage must be disjoint from recovery repositories",
        ));
    }
    Ok(())
}

fn require_record(policy: &PolicyState, record: &SignedControlRecord) -> Result<()> {
    let retained = record
        .record
        .sequence
        .checked_sub(1)
        .and_then(|index| usize::try_from(index).ok())
        .and_then(|index| policy.records().get(index));
    if retained != Some(record) {
        return Err(invalid(
            "prepared candidate does not retain the exact pending control",
        ));
    }
    Ok(())
}

fn pending_evidence(
    candidate: &Repository,
    pending: &PendingIntent,
) -> Result<Vec<VerifiedCheckpointAdvance>> {
    if pending.operation.project() != candidate.project() {
        return Err(invalid("prepared candidate has a foreign pending project"));
    }
    let declarations: BTreeMap<_, _> = candidate
        .authority_declarations()?
        .into_iter()
        .map(|anchor| (anchor.domain(), anchor))
        .collect();
    if matches!(
        pending.operation,
        PendingPolicyOperation::ActivateCredentialLifecycle { .. }
    ) && candidate.profile()? != RepositoryProfile::CredentialLifecycle
    {
        return Err(invalid(
            "prepared candidate has not activated credential lifecycle",
        ));
    }
    let mut actual = Vec::with_capacity(pending.targets.len());
    for target in &pending.targets {
        let target = TrustPin::restore_trusted_local_record(target.clone())?;
        let anchor = declarations
            .get(&target.domain())
            .ok_or_else(|| invalid("prepared candidate omits a pending authority"))?;
        if *anchor != target.anchor() {
            return Err(invalid(
                "prepared candidate substitutes a pending authority root",
            ));
        }
        let mut checkpoints = vec![target.checkpoint().head];
        if let PendingPolicyOperation::AppendControl {
            remembered: Some(head),
            ..
        } = &pending.operation
        {
            checkpoints.push(*head);
        }
        let policy = candidate.authority_policy_snapshot_with_checkpoints(anchor, &checkpoints)?;
        match &pending.operation {
            PendingPolicyOperation::AppendControl { record, .. } => {
                require_record(&policy, record)?
            }
            PendingPolicyOperation::RegisterAuthority {
                anchor: expected,
                activation,
            } => {
                if expected != anchor {
                    return Err(invalid(
                        "prepared candidate has a different pending declaration",
                    ));
                }
                if let Some(record) = activation {
                    require_record(&policy, record)?;
                }
            }
            PendingPolicyOperation::ActivateCredentialLifecycle { activations, .. } => {
                let record = activations
                    .iter()
                    .find(|record| record.record.domain == target.domain())
                    .ok_or_else(|| invalid("pending activation domain is missing"))?;
                require_record(&policy, record)?;
            }
        }
        actual.push(target.advance_verified_policy(&policy)?);
    }
    Ok(actual)
}

type CandidatePolicy = (
    Option<PendingIntent>,
    Option<Vec<VerifiedCheckpointAdvance>>,
);

fn validate_candidate(guard: &StoreGuard, candidate: &Repository) -> Result<CandidatePolicy> {
    let project = candidate.project();
    let pending = guard.pending(project)?;
    let result = (|| {
        let mut pins: BTreeMap<_, _> = guard
            .recovery_pins(project)?
            .into_iter()
            .map(|pin| (pin.domain(), pin))
            .collect();
        // One policy snapshot at a time; inspect every domain even after a
        // refusal, so a later valid revocation never becomes forgotten evidence.
        let mut refusal = None;
        for anchor in candidate.authority_declarations()? {
            let observed: Result<()> = (|| {
                let pin = pins
                    .remove(&anchor.domain())
                    .ok_or(crate::Error::Unpinned)?;
                if pin.anchor() != anchor {
                    return Err(invalid(
                        "prepared authority root differs from independent enrollment",
                    ));
                }
                let policy = candidate.authority_policy_snapshot(&anchor, None)?;
                let advance = pin.advance_verified_policy(&policy)?;
                guard.learn_storage_policy(pending.as_ref(), &advance)?;
                Ok(())
            })();
            if let Err(error) = observed
                && refusal.is_none()
            {
                refusal = Some(error);
            }
        }
        if pins.values().any(|pin| pin.checkpoint().sequence != 0) && refusal.is_none() {
            refusal = Some(invalid(
                "prepared candidate omits an independently known policy domain",
            ));
        }
        if let Some(error) = refusal {
            return Err(error);
        }
        let actual = pending
            .as_ref()
            .map(|pending| pending_evidence(candidate, pending))
            .transpose()?;
        Ok(actual)
    })();
    result
        .map(|actual| (pending.clone(), actual))
        .map_err(|error| contextual(error, pending.as_ref(), RepositoryWriteStatus::NotAttempted))
}

/// Revalidate independently enrolled roots and all known project floors while
/// holding the host guard, publish only into a new destination, then complete
/// an exact retained host policy operation. No source write or missing policy
/// operation is replayed. A failed finalization can leave a published replica.
pub fn recover_prepared(
    store: &TrustStore,
    mut prepared: PreparedStorageRecovery,
    destination: impl AsRef<Path>,
    confirmation: ContentId,
) -> Result<StorageRecoveryReceipt> {
    if prepared.summary().confirmation != confirmation {
        return Err(invalid("prepared storage recovery confirmation mismatch"));
    }
    require_disjoint(store.path(), prepared.source_path(), destination.as_ref())?;
    prepared.revalidate_source()?;
    let observed_pending = {
        // Preserve every valid observed policy before staging can fail. This is
        // observation, not an authorization decision frozen across unlocked I/O.
        let guard = store.guard()?;
        validate_candidate(&guard, prepared.proposed_repository())?.0
    };
    prepared
        .stage_publication_for(destination.as_ref())
        .map_err(|error| {
            contextual(
                error.into(),
                observed_pending.as_ref(),
                RepositoryWriteStatus::NotAttempted,
            )
        })?;
    let guard = store.guard()?;
    // Re-evaluate current independent floors and pending input after staging.
    let (pending, actual) = validate_candidate(&guard, prepared.proposed_repository())?;
    let result = (|| {
        let (_repository, recovery) = prepared
            .publish_proposed(destination, confirmation)
            .map_err(|error| {
                contextual(
                    error.into(),
                    pending.as_ref(),
                    RepositoryWriteStatus::Uncertain,
                )
            })?;
        let policy_operation = match (pending.as_ref(), actual.as_ref()) {
            (Some(pending), Some(actual)) => {
                Some(guard.finalize(pending.id, actual).map_err(|error| {
                    let mut error = contextual(
                        error.into(),
                        Some(pending),
                        RepositoryWriteStatus::ReturnedSuccess,
                    );
                    error.retained_result = serde_json::to_value(&recovery).ok();
                    error
                })?)
            }
            _ => None,
        };
        Ok(StorageRecoveryReceipt {
            recovery,
            policy_operation,
            independent_policy_verified: true,
            shared_admission: false,
        })
    })();
    result.map_err(|error: CoordinatedError| {
        if error.operation.is_some()
            || error.repository_write != RepositoryWriteStatus::NotAttempted
        {
            error
        } else {
            contextual(error, pending.as_ref(), RepositoryWriteStatus::NotAttempted)
        }
    })
}

#[cfg(test)]
mod failure_tests {
    use super::*;
    use bimv_core::{
        DomainId, PreparedRecoveryLimits, ProjectId, UserId,
        identity::{
            crypto::{MemorySigner, Signer},
            policy::{ControlChange, Permission, Subject, TrustAnchor},
            trust::{TRUST_PROFILE, TrustEnrollment},
        },
    };
    use std::fs;

    fn prepared(path: &Path) {
        let guard = path.join(".bimv-storage");
        let mut floors: Vec<_> = fs::read_dir(guard.join("floors"))
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let bytes = fs::read(path).unwrap();
                let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                (value["sequence"].as_u64().unwrap(), bytes, value)
            })
            .collect();
        floors.sort_by_key(|floor| floor.0);
        let (_, next, value) = floors.pop().unwrap();
        let previous = value["previous"].as_str().unwrap();
        let prior = fs::read(guard.join("floors").join(format!("{previous}.json"))).unwrap();
        let witness = format!(
            "{{\"state\":\"prepared\",\"prior\":{},\"next\":{}}}",
            std::str::from_utf8(&prior).unwrap(),
            std::str::from_utf8(&next).unwrap()
        );
        let body = format!("{{\"version\":1,\"witness\":{witness}}}");
        let mut bytes = b"bimv/storage-witness/v1\0".to_vec();
        bytes.extend(body.as_bytes());
        let checksum = ContentId::hash(&bytes);
        fs::write(
            guard.join("witness.json"),
            format!("{{\"version\":1,\"witness\":{witness},\"checksum\":\"{checksum}\"}}"),
        )
        .unwrap();
    }

    #[test]
    fn published_candidate_survives_host_completion_failure_and_exact_policy_recovery() {
        let directory = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let project = ProjectId::from_bytes([1; 16]);
        let mut root = MemorySigner::from_seed([3; 32]);
        let anchor = TrustAnchor::new(project, DomainId::from_bytes([2; 16]), root.public_key());
        let store = TrustStore::create_new(directory.path().join("account")).unwrap();
        let enrollment = TrustEnrollment {
            profile: TRUST_PROFILE,
            project,
            domain: anchor.domain(),
            root: *anchor.root(),
        };
        store
            .bootstrap(
                &enrollment,
                enrollment.fingerprint(),
                enrollment.digest().unwrap(),
            )
            .unwrap();
        let source = directory.path().join("source");
        let destination = directory.path().join("published");
        let repo = Repository::create(&source, project).unwrap();
        repo.enable_authority_journal().unwrap();
        repo.register_authority(anchor.clone()).unwrap();
        let policy = PolicyState::new(anchor.clone());
        let body = policy.prepare_control(
            ControlChange::Enroll {
                subject: Subject::User(UserId::from_bytes([4; 16])),
                public_key: MemorySigner::from_seed([4; 32]).public_key(),
                permissions: vec![Permission::Comment],
            },
            root.public_key().credential_id(),
        );
        let digest = body.digest().unwrap();
        let record = SignedControlRecord::sign_record(body, &mut root, digest).unwrap();
        let pin = store.pin(project, anchor.domain()).unwrap();
        let observed = pin.advance_verified_policy(&policy).unwrap();
        let mut next = policy.clone();
        next.apply(record.clone()).unwrap();
        let projected = observed.next().advance_verified_policy(&next).unwrap();
        let pending = store
            .stage(
                PendingPolicyOperation::AppendControl {
                    anchor: anchor.clone(),
                    remembered: None,
                    expected_policy: record.record.previous,
                    record: record.clone(),
                },
                &[observed],
                &[projected],
            )
            .unwrap();
        repo.append_control(&anchor, record.record.previous, record)
            .unwrap();
        drop(repo);
        prepared(&source);
        let source_witness = fs::read(source.join(".bimv-storage/witness.json")).unwrap();
        let prepared =
            Repository::prepare_storage_recovery(&source, PreparedRecoveryLimits::default())
                .unwrap();
        let confirmation = prepared.summary().confirmation;
        // The first host write learns the proposed policy. Fail the following
        // finalization after its durable independent witness is retained.
        crate::witness::fault::set_after(crate::witness::fault::Phase::AfterWitness, 1, false);
        let error = recover_prepared(&store, prepared, &destination, confirmation).unwrap_err();
        assert_eq!(
            error.repository_write,
            RepositoryWriteStatus::ReturnedSuccess
        );
        assert!(error.pending_recovery);
        assert!(error.retained_result.is_some());
        // Reopening host state may finish its exact durable finalization;
        // either outcome retains the original operation rather than guessing.
        assert!(store.pending(project).unwrap().is_none());
        assert_eq!(
            store
                .guard()
                .unwrap()
                .receipt(pending.id)
                .unwrap()
                .unwrap()
                .id,
            pending.id
        );
        assert_eq!(
            fs::read(source.join(".bimv-storage/witness.json")).unwrap(),
            source_witness
        );
        let recovered = Repository::open(&destination).unwrap();
        let receipt =
            crate::repository::recover_policy_operation(&store, &recovered, pending.id).unwrap();
        assert_eq!(receipt.id, pending.id);
        assert!(store.pending(project).unwrap().is_none());
        assert_eq!(
            recovered
                .authority_policy_snapshot(&anchor, None)
                .unwrap()
                .head(),
            next.head()
        );
    }
}
