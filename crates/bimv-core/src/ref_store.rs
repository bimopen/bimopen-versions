// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Atomic local-draft reference publication from a privately checked Ready state.
//!
//! The event and guarded completion are retained data, not authorization or
//! native-model evidence. Imported events are never instructions to move refs.
use crate::{
    ContentId, Error, MaintenanceLimits, RebaseAuditReport, Receipt, Repository, Result,
    TransactionId, VerificationReport,
    native_write::NativeWrite,
    rebase_data::{self, MAX_SMALL_RECORD_BYTES, RebasePhase},
    rebase_guarded::{GuardedRebaseContext, RebasePurpose, guarded_request_commitment},
    rebase_store::{self, PreparedRebaseWorkspace},
    rebase_writer_limits::{WriterBudget, plan_encoded_len},
    ref_event::{
        MAX_REF_GUARDS, MAX_REF_UPDATE_EVENT_BYTES, MAX_REF_UPDATE_REQUEST_BYTES, RefGuard,
        RefState, RefUpdateEvent, RefUpdateRequest,
    },
    repository::{META, REFS, TRANSACTIONS, read_head},
    schema::{self, Profile, REF_EVENTS},
    tree::EditBudget,
    verification::verify_selected_revisions,
};
use redb::{Durability, ReadableTable};
use serde::Serialize;
use std::{mem::size_of, time::Instant};

/// One exact retained publication outcome. This is diagnostic result data, not
/// a prepared-operation certificate or evidence of verified human attribution.
#[derive(Clone, Debug, Serialize)]
pub struct RebasePublicationReceipt {
    pub event_id: ContentId,
    pub event_transaction: TransactionId,
    pub completion: Receipt,
    pub replayed: bool,
    /// Typed writer work; complete guard closure observations are separate.
    pub work: RebaseAuditReport,
    pub guard_closure: VerificationReport,
}

fn charge_add(a: u64, b: usize) -> Result<u64> {
    a.checked_add(b as u64)
        .ok_or(Error::Limit("reference publication scratch"))
}
// Conservative simultaneous logical retention: owned event strings/guard rows,
// bounded event/request encoders, both owned completion values and their inner
// encoding, plan encoding, and fixed metadata. StageWorkspace independently
// charges its generated nodes and changed-value checks to this SAME budget.
fn publication_scratch(prepared: &PreparedRebaseWorkspace<'_>) -> Result<u64> {
    let mut bytes = plan_encoded_len(prepared.plan())?;
    for amount in [
        MAX_REF_UPDATE_REQUEST_BYTES,
        3 * MAX_REF_UPDATE_EVENT_BYTES,
        4 * MAX_SMALL_RECORD_BYTES,
        MAX_REF_GUARDS * size_of::<RefGuard>(),
        size_of::<RefUpdateEvent>(),
        size_of::<crate::CommitRequest>(),
        2 * size_of::<crate::Change>(),
        4096 + 2048,
    ] {
        bytes = charge_add(bytes, amount)?;
    }
    Ok(bytes)
}

pub(crate) fn source_guard(
    refs: &impl ReadableTable<&'static str, &'static [u8]>,
    request: &RefUpdateRequest,
) -> Result<()> {
    let actual = match refs.get(request.source.as_str())? {
        None => RefState::Absent,
        Some(row) => match read_head(row.value())? {
            None => RefState::PresentEmpty,
            Some(id) => RefState::Present(id),
        },
    };
    if actual != request.expected_source {
        return Err(Error::HeadChanged);
    }
    Ok(())
}
pub(crate) fn event_retained(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    transaction: TransactionId,
    expected: &[u8],
    budget: &WriterBudget,
) -> Result<bool> {
    budget.fetch(0)?;
    budget.rows(1)?;
    let Some(row) = table.get(transaction.as_bytes().as_slice())? else {
        return Ok(false);
    };
    budget.immutable_bytes(charge_add(16, row.value().len())?)?;
    if row.value() != expected {
        return Err(Error::TransactionReused);
    }
    Ok(true)
}

pub(crate) fn stage_reference_publication(
    tx: &NativeWrite,
    request: &RefUpdateRequest,
    canonical: &[u8],
) -> Result<()> {
    let RefState::Present(replacement) = request.replacement_source else {
        return Err(Error::Invalid(
            "publication replacement must be present".into(),
        ));
    };
    tx.open_table(REF_EVENTS)?
        .insert(request.transaction.as_bytes().as_slice(), canonical)?;
    tx.open_table(REFS)?
        .insert(request.source.as_str(), replacement.as_bytes().as_slice())?;
    Ok(())
}

fn completion_retained(
    tx: &NativeWrite,
    transaction: TransactionId,
    fingerprint: ContentId,
    budget: &WriterBudget,
) -> Result<bool> {
    budget.fetch(0)?;
    budget.rows(1)?;
    let table = tx.open_table(TRANSACTIONS)?;
    let Some(row) = table.get(transaction.as_bytes().as_slice())? else {
        return Ok(false);
    };
    let bytes = row.value();
    budget.immutable_bytes(charge_add(16, bytes.len())?)?;
    if bytes.len() != 64 {
        return Err(Error::Integrity(
            "invalid publication completion receipt".into(),
        ));
    }
    if &bytes[..32] != fingerprint.as_bytes() {
        return Err(Error::TransactionReused);
    }
    Ok(true)
}

impl Repository {
    /// Publish the exact Ready mapped tip and retain event plus completion in
    /// one protected native transaction. Fresh publication requires LocalDraft
    /// reference-event capability and every bound current reference predicate.
    ///
    /// Exact historical retries verify both immutable outcomes without moving
    /// refs or requiring their old heads to remain current. Mixed fresh/retained
    /// outcomes refuse. Private preparation and additional guard closure are
    /// generic correspondence; callers still own native/semantic validation.
    pub fn publish_rebase(
        &self,
        prepared: &PreparedRebaseWorkspace<'_>,
        request: &RefUpdateRequest,
    ) -> Result<RebasePublicationReceipt> {
        let start = Instant::now();
        let profile = prepared.check(self)?;
        if profile != Profile::RefDraft {
            return Err(Error::Invalid(
                "fresh reference publication requires local draft event capability".into(),
            ));
        }
        if !matches!(prepared.state().phase, RebasePhase::Ready) {
            return Err(Error::Invalid(
                "reference publication requires privately prepared Ready state".into(),
            ));
        }
        request.validate()?;
        let limits = prepared.limits();
        let budget = prepared.writer_budget(start)?;
        let scratch = publication_scratch(prepared)?;
        budget.reserve(scratch)?;
        let event = RefUpdateEvent::new(request.clone())?;
        let canonical = event.canonical_bytes()?;
        let event_id = event.id()?;
        if canonical.len() as u64 > limits.max_object_bytes {
            return Err(Error::Limit("reference publication event bytes"));
        }
        limits.counts(0, 0, 2)?;
        if charge_add(16, canonical.len())? > limits.max_bytes {
            return Err(Error::Limit("reference publication bytes"));
        }
        let completion = rebase_data::publication_completion_request(
            prepared.plan(),
            prepared.genesis(),
            prepared.state(),
            prepared.checkpoint(),
            &event,
        )?;
        let context = GuardedRebaseContext {
            purpose: RebasePurpose::PublishCompletion,
            project: self.project(),
            operation: prepared.plan().operation,
            plan: prepared.state().plan,
            genesis: Some(prepared.genesis()),
            workspace_predecessor: Some(prepared.checkpoint()),
        };
        let fingerprint = guarded_request_commitment(&context, &completion, self.draft_limits())?;
        let guard_closure = verify_guard_closure(self, profile, request, limits, start)?;
        budget.checkpoint()?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        tx.set_two_phase_commit(true);
        rebase_store::check_project(&tx, self, profile)?;
        crate::ref_namespace::ensure_event_write(&tx, profile, request.transaction)?;
        crate::ref_namespace::ensure_model_write(&tx, profile, request.completion_transaction)?;
        let replayed = event_retained(
            &tx.open_table(REF_EVENTS)?,
            request.transaction,
            &canonical,
            &budget,
        )?;
        if replayed
            != completion_retained(&tx, request.completion_transaction, fingerprint, &budget)?
        {
            return Err(Error::TransactionReused);
        }
        if !replayed {
            budget.rows(
                (request.read_guards.len() as u64)
                    .checked_add(1)
                    .ok_or(Error::Limit("reference publication guard work"))?,
            )?;
            source_guard(&tx.open_table(REFS)?, request)?;
            rebase_store::check_guards(&tx, &request.read_guards)?;
        }
        let retained_completion = rebase_store::stage_workspace(
            self,
            &tx,
            &completion,
            fingerprint,
            &budget,
            &mut EditBudget::default(),
        )?;
        if retained_completion.replayed != replayed {
            return Err(Error::Integrity(
                "publication retention changed inside writer".into(),
            ));
        }
        if !replayed {
            stage_reference_publication(&tx, request, &canonical)?;
        }
        // All report construction/fallible accounting precedes native commit;
        // successful guarded completion is the only fresh acknowledgment.
        drop(completion);
        drop(canonical);
        drop(event);
        budget.release(scratch)?;
        let work = budget.finish()?;
        if !replayed {
            tx.commit()?;
        }
        Ok(RebasePublicationReceipt {
            event_id,
            event_transaction: request.transaction,
            completion: retained_completion,
            replayed,
            work,
            guard_closure,
        })
    }
}

fn verify_guard_closure(
    repository: &Repository,
    expected: Profile,
    request: &RefUpdateRequest,
    mut limits: MaintenanceLimits,
    start: Instant,
) -> Result<VerificationReport> {
    limits.max_duration = limits.max_duration.min(limits.rebase_audit.max_duration);
    limits.deadline(start)?;
    let read = repository.db.begin_read()?;
    if schema::read_profile(&read)? != expected {
        return Err(Error::Invalid(
            "native repository capability changed; reopening required".into(),
        ));
    }
    if read
        .open_table(META)?
        .get("project")?
        .is_none_or(|row| row.value() != repository.project().as_bytes())
    {
        return Err(Error::Integrity(
            "publication guard project mismatch".into(),
        ));
    }
    let mut roots = [ContentId::from_bytes([0; 32]); MAX_REF_GUARDS];
    let mut count = 0;
    for guard in &request.read_guards {
        if let RefState::Present(id) = guard.state {
            roots[count] = id;
            count += 1;
        }
    }
    roots[..count].sort_unstable();
    let mut unique = 0;
    for index in 0..count {
        if index == 0 || roots[index] != roots[index - 1] {
            roots[unique] = roots[index];
            unique += 1;
        }
    }
    if unique == 0 {
        return Err(Error::Invalid(
            "publication requires retained guard revisions".into(),
        ));
    }
    verify_selected_revisions(&read, repository.project(), &roots[..unique], limits, start)
}

#[cfg(test)]
mod fault_tests {
    use super::*;
    use crate::{
        Change, CommitRequest, ElementId, PreparedRecoveryLimits, ProjectId, RebaseOperationId,
        RecoveryLimits,
        native_write::recovery_fault::{self, Boundary},
        rebase_data::{RebaseDecision, RebaseMode, RebasePlan},
        ref_event::RefOnto,
    };
    use serde::Deserialize;
    use std::{fs, path::Path, process::Command};

    #[derive(Serialize, Deserialize)]
    struct Evidence {
        request: RefUpdateRequest,
        genesis: ContentId,
        ready: ContentId,
        original: ContentId,
        onto: ContentId,
    }
    fn transaction(mark: u8) -> TransactionId {
        TransactionId::from_bytes([mark; 16])
    }
    fn model(
        repository: &Repository,
        branch: &str,
        mark: u8,
        parent: Option<ContentId>,
        old: Option<&[u8]>,
        value: &[u8],
    ) -> ContentId {
        repository
            .commit(&CommitRequest {
                branch: branch.into(),
                transaction: transaction(mark),
                expected_head: parent,
                changes: vec![Change {
                    element: ElementId::from_bytes([7; 16]),
                    expected: old.map(Repository::blob_id),
                    value: Some(value.to_vec()),
                }],
                message: "Retained publication fault fixture".into(),
            })
            .unwrap()
            .revision
    }
    fn ready(path: &Path) -> (Repository, Evidence) {
        let repository = Repository::create(path, ProjectId::from_bytes([101; 16])).unwrap();
        let boundary = model(&repository, "main", 1, None, None, b"base");
        let original = model(
            &repository,
            "main",
            2,
            Some(boundary),
            Some(b"base"),
            b"selected",
        );
        repository
            .create_branch("upstream", Some(boundary))
            .unwrap();
        let onto = model(
            &repository,
            "upstream",
            3,
            Some(boundary),
            Some(b"base"),
            b"selected",
        );
        repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        repository
            .upgrade_ref_events(MaintenanceLimits::default())
            .unwrap();
        let project = repository.project();
        let operation = RebaseOperationId::from_bytes([102; 16]);
        let sources = vec![original];
        let plan = RebasePlan {
            project,
            operation,
            adapter_profile: 1,
            native_codec: 2,
            projection: 1,
            replay_mode: RebaseMode::LinearSource,
            source: "main".into(),
            original_tip: original,
            boundary,
            onto: RefOnto::ObservedHead {
                branch: "upstream".into(),
                revision: onto,
            },
            candidate: "candidate".into(),
            archive: "archive".into(),
            workspace: "workspace".into(),
            selected_range_commitment: rebase_data::range_commitment(
                project, operation, boundary, &sources,
            )
            .unwrap(),
            sources,
        };
        let genesis = {
            let p = repository
                .prepare_rebase_start(&plan, MaintenanceLimits::default())
                .unwrap();
            repository
                .start_rebase(&p, transaction(10))
                .unwrap()
                .revision
        };
        let decision = {
            let p = repository
                .prepare_rebase_workspace(genesis, genesis, MaintenanceLimits::default())
                .unwrap();
            let d = RebaseDecision {
                context: p
                    .step_context(ContentId::hash(b"explicit opaque fault-fixture choice"))
                    .unwrap(),
                decision_profile: 1,
                payload: b"mapped state already equals selected bytes".to_vec(),
            };
            repository
                .record_rebase_decision(&p, &d, transaction(11))
                .unwrap()
                .revision
        };
        let ready = {
            let p = repository
                .prepare_rebase_workspace(genesis, decision, MaintenanceLimits::default())
                .unwrap();
            repository
                .skip_rebase_step(&p, transaction(12))
                .unwrap()
                .revision
        };
        let mut read_guards = vec![
            RefGuard {
                branch: "archive".into(),
                state: RefState::Present(original),
            },
            RefGuard {
                branch: "candidate".into(),
                state: RefState::Present(onto),
            },
            RefGuard {
                branch: "workspace".into(),
                state: RefState::Present(ready),
            },
            RefGuard {
                branch: "upstream".into(),
                state: RefState::Present(onto),
            },
        ];
        read_guards.sort_unstable_by(|a, b| a.branch.cmp(&b.branch));
        let request = RefUpdateRequest {
            project,
            transaction: transaction(20),
            operation,
            source: "main".into(),
            expected_source: RefState::Present(original),
            replacement_source: RefState::Present(onto),
            plan_checkpoint: genesis,
            mapping_checkpoint: ready,
            ownership_checkpoint: genesis,
            selected_range_commitment: plan.selected_range_commitment,
            archive: plan.archive,
            archive_head: original,
            onto: plan.onto,
            candidate: plan.candidate,
            workspace: plan.workspace,
            completion_transaction: transaction(21),
            completion_message: "Atomic publication fault boundary".into(),
            read_guards,
        };
        (
            repository,
            Evidence {
                request,
                genesis,
                ready,
                original,
                onto,
            },
        )
    }

    #[test]
    #[ignore = "invoked by the publication boundary parent test"]
    fn publication_fault_worker() {
        let Some(directory) = std::env::var_os("BIMV_REF_PUBLICATION_FAULT_DIRECTORY") else {
            return;
        };
        let directory = std::path::PathBuf::from(directory);
        let phase = std::env::var("BIMV_REF_PUBLICATION_FAULT_PHASE").unwrap();
        let (repository, evidence) = ready(&directory.join("source"));
        fs::write(
            directory.join("evidence.json"),
            serde_json::to_vec(&evidence).unwrap(),
        )
        .unwrap();
        let prepared = repository
            .prepare_rebase_workspace(
                evidence.genesis,
                evidence.ready,
                MaintenanceLimits::default(),
            )
            .unwrap();
        recovery_fault::arm(match phase.as_str() {
            "prepared" => Boundary::Prepared,
            "native" => Boundary::NativeCommitted,
            "completed" => Boundary::Completed,
            _ => panic!("unknown publication fault boundary"),
        });
        repository
            .publish_rebase(&prepared, &evidence.request)
            .unwrap();
        fs::write(
            directory.join("acknowledged"),
            b"unexpected fresh acknowledgment",
        )
        .unwrap();
        panic!("armed publication boundary was not reached");
    }

    #[test]
    fn event_source_and_completion_recover_together_across_each_commit_boundary() {
        for phase in ["prepared", "native", "completed"] {
            let directory = tempfile::tempdir().unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "ref_store::fault_tests::publication_fault_worker",
                    "--nocapture",
                ])
                .env("BIMV_REF_PUBLICATION_FAULT_DIRECTORY", directory.path())
                .env("BIMV_REF_PUBLICATION_FAULT_PHASE", phase)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(87),
                "publication boundary {phase}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(!directory.path().join("acknowledged").exists());
            let evidence: Evidence =
                serde_json::from_slice(&fs::read(directory.path().join("evidence.json")).unwrap())
                    .unwrap();
            let source = directory.path().join("source");
            let destination = directory.path().join("recovered");
            let native = fs::read(source.join("repository.redb")).unwrap();
            let witness = fs::read(source.join(".bimv-storage/witness.json")).unwrap();
            let recovered = if phase == "completed" {
                Repository::recover_completed_storage(
                    &source,
                    &destination,
                    RecoveryLimits::default(),
                )
                .unwrap()
                .0
            } else {
                assert!(matches!(
                    Repository::open(&source),
                    Err(Error::StorageQuarantined(_))
                ));
                let prepared = Repository::prepare_storage_recovery(
                    &source,
                    PreparedRecoveryLimits::default(),
                )
                .unwrap();
                let confirmation = prepared.summary().confirmation;
                prepared
                    .publish_proposed(&destination, confirmation)
                    .unwrap()
                    .0
            };
            assert_eq!(recovered.head("main").unwrap(), Some(evidence.onto));
            assert_eq!(recovered.head("archive").unwrap(), Some(evidence.original));
            assert_eq!(recovered.head("candidate").unwrap(), Some(evidence.onto));
            assert_ne!(recovered.head("workspace").unwrap(), Some(evidence.ready));
            assert_eq!(
                recovered
                    .verify(MaintenanceLimits::default())
                    .unwrap()
                    .ref_events,
                1
            );
            let before = fs::read(destination.join(".bimv-storage/witness.json")).unwrap();
            let checked = recovered
                .prepare_rebase_workspace(
                    evidence.genesis,
                    evidence.ready,
                    MaintenanceLimits::default(),
                )
                .unwrap();
            let receipt = recovered
                .publish_rebase(&checked, &evidence.request)
                .unwrap();
            assert!(receipt.replayed && receipt.completion.replayed);
            assert_eq!(
                recovered.head("workspace").unwrap(),
                Some(receipt.completion.revision)
            );
            assert_eq!(
                fs::read(destination.join(".bimv-storage/witness.json")).unwrap(),
                before
            );
            assert_eq!(fs::read(source.join("repository.redb")).unwrap(), native);
            assert_eq!(
                fs::read(source.join(".bimv-storage/witness.json")).unwrap(),
                witness
            );
        }
    }
}
