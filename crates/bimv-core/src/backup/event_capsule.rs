// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Transfer one retained publication and its exact immutable dependencies.
use super::*;
use crate::{
    TransactionId, codec,
    ref_event::{RefOnto, RefState},
    schema::{self, Profile},
    verification::{IntegrityTables, verify_selected_tables_then},
};
use redb::{ReadTransaction, TableDefinition};
use tempfile::{NamedTempFile, TempDir};

mod thin;
mod transport;
pub use thin::RefEventDeltaReport;
pub use transport::{
    RefEventArtifact, RefEventArtifactKind, RefEventFrame, RefEventFrameKind,
    inspect_ref_event_artifact,
};

const RECEIPTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("selected_receipts");

#[derive(Clone, Debug, Serialize)]
pub struct RefEventCapsuleReport {
    pub project: ProjectId,
    pub snapshot: ContentId,
    pub event: ContentId,
    pub transaction: TransactionId,
    pub bytes: u64,
    pub objects: u64,
    pub receipts: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct RefEventImportReport {
    pub capsule: RefEventCapsuleReport,
    pub objects_inserted: u64,
    pub receipts_inserted: u64,
    pub replayed: bool,
}

struct Selection {
    event: ContentId,
    canonical: Vec<u8>,
    roots: Vec<ContentId>,
}

fn invalid(message: &str) -> Error {
    Error::Integrity(message.into())
}

fn require_scope(profile: Profile) -> Result<()> {
    if profile.base() != Profile::Draft || !profile.has_ref_events() {
        return Err(Error::Invalid(
            "reference event exchange requires event-enabled LocalDraft storage".into(),
        ));
    }
    Ok(())
}

fn select(
    tx: &ReadTransaction,
    project: ProjectId,
    transaction: TransactionId,
    limits: MaintenanceLimits,
) -> Result<Selection> {
    let events = tx.open_table(REF_EVENTS)?;
    let row = events
        .get(transaction.as_bytes().as_slice())?
        .ok_or_else(|| Error::Invalid("retained reference event does not exist".into()))?;
    let bytes = row.value();
    if bytes.len() > MAX_REF_UPDATE_EVENT_BYTES || bytes.len() as u64 > limits.max_object_bytes {
        return Err(Error::Limit("selected reference event bytes"));
    }
    let event = RefUpdateEvent::decode(bytes)?;
    let canonical = event.canonical_bytes()?;
    let request = &event.request;
    if canonical.as_slice() != bytes
        || request.project != project
        || request.transaction != transaction
    {
        return Err(invalid("selected reference event key or bytes disagree"));
    }
    let receipts = tx.open_table(TRANSACTIONS)?;
    let completion = receipts
        .get(request.completion_transaction.as_bytes().as_slice())?
        .ok_or_else(|| invalid("selected reference event completion is missing"))?;
    let completion = completion.value();
    if completion.len() != 64 {
        return Err(invalid(
            "invalid selected reference event completion receipt",
        ));
    }
    let onto = match request.onto {
        RefOnto::ObservedHead { revision, .. } | RefOnto::PinnedRevision { revision } => revision,
    };
    let mut roots = vec![
        request.plan_checkpoint,
        request.mapping_checkpoint,
        request.ownership_checkpoint,
        request.archive_head,
        onto,
        ContentId::from_bytes(completion[32..].try_into().expect("checked receipt")),
    ];
    for state in [request.expected_source, request.replacement_source]
        .into_iter()
        .chain(request.read_guards.iter().map(|guard| guard.state))
    {
        if let RefState::Present(revision) = state {
            roots.push(revision);
        }
    }
    roots.sort_unstable();
    roots.dedup();
    Ok(Selection {
        event: event.id()?,
        canonical,
        roots,
    })
}

fn remaining(mut limits: MaintenanceLimits, start: Instant) -> Result<MaintenanceLimits> {
    let elapsed = start.elapsed();
    limits.max_duration = limits
        .max_duration
        .checked_sub(elapsed)
        .filter(|duration| !duration.is_zero())
        .ok_or(Error::Limit("reference event exchange duration"))?;
    limits.rebase_audit.max_duration = limits.rebase_audit.max_duration.saturating_sub(elapsed);
    Ok(limits)
}

fn verify_selection<T>(
    tx: &ReadTransaction,
    project: ProjectId,
    selection: &Selection,
    limits: MaintenanceLimits,
    start: Instant,
    done: impl FnOnce(&redb::Table<'_, &'static [u8], &'static [u8]>, VerificationReport) -> Result<T>,
) -> Result<T> {
    verify_selected_tables_then(
        IntegrityTables {
            source_ref_events: None,
            objects: tx.open_table(OBJECTS)?,
            transactions: tx.open_table(TRANSACTIONS)?,
            ref_events: Some(tx.open_table(REF_EVENTS)?),
        },
        project,
        true,
        &selection.roots,
        limits,
        start,
        done,
    )
}

fn write_selection<T>(
    tx: &ReadTransaction,
    project: ProjectId,
    transaction: TransactionId,
    output: &mut impl Write,
    limits: MaintenanceLimits,
    start: Instant,
    choose: impl FnOnce(&ReadTransaction, &redb::Table<'_, &'static [u8], &'static [u8]>) -> Result<T>,
) -> Result<(RefEventCapsuleReport, T)> {
    let profile = schema::read_profile(tx)?;
    require_scope(profile)?;
    if tx
        .open_table(META)?
        .get("project")?
        .is_none_or(|v| v.value() != project.as_bytes())
    {
        return Err(invalid("reference event source project changed"));
    }
    let selection = select(tx, project, transaction, limits)?;
    verify_selection(
        tx,
        project,
        &selection,
        limits,
        start,
        |selected, verified| {
            let chosen = choose(tx, selected)?;
            let receipts = verified.transactions;
            limits.counts(
                verified.objects,
                0,
                receipts
                    .checked_add(1)
                    .ok_or(Error::Limit("capsule transaction count"))?,
            )?;
            let mut encoder = Encoder {
                inner: output,
                hash: Sha256::new(),
                bytes: 0,
                limits,
                start,
            };
            write_header(
                &mut encoder,
                profile,
                project,
                ArchiveCounts {
                    base: [verified.objects, 0, receipts],
                    ref_events: 1,
                    ..Default::default()
                },
            )?;
            // The selected index is object-ID ordered. A disposable disk index
            // orders just its model receipts without traversing source history.
            let scratch = redb::Database::builder()
                .set_cache_size(16 << 20)
                .create_file(tempfile::tempfile()?)?;
            let mut write = scratch.begin_write()?;
            write.set_durability(Durability::None)?;
            let mut selected_receipts = write.open_table(RECEIPTS)?;
            let objects = tx.open_table(OBJECTS)?;
            let transactions = tx.open_table(TRANSACTIONS)?;
            for row in selected.iter()? {
                limits.deadline(start)?;
                let (key, _) = row?;
                let id = key.value();
                let object = objects
                    .get(id)?
                    .ok_or_else(|| invalid("selected event object is missing"))?;
                let bytes = object.value();
                encoder.write(id)?;
                encoder.write(&(bytes.len() as u64).to_be_bytes())?;
                encoder.write(bytes)?;
                if matches!(
                    bytes.get(3).copied(),
                    Some(codec::REVISION | codec::MERGE_REVISION)
                ) {
                    let revision = crate::RevisionEnvelope::decode(bytes)?;
                    let transaction = revision.transaction();
                    let key = transaction.as_bytes().as_slice();
                    let receipt = transactions
                        .get(key)?
                        .ok_or_else(|| invalid("selected event receipt is missing"))?;
                    if selected_receipts.insert(key, receipt.value())?.is_some() {
                        return Err(invalid("selected event repeats a model transaction"));
                    }
                }
            }
            if selected_receipts.len()? != receipts {
                return Err(invalid("selected event receipt count changed"));
            }
            for row in selected_receipts.iter()? {
                let (key, value) = row?;
                encoder.write(key.value())?;
                encoder.write(value.value())?;
            }
            encoder.write(transaction.as_bytes())?;
            encoder.write(&(selection.canonical.len() as u64).to_be_bytes())?;
            encoder.write(&selection.canonical)?;
            let (snapshot, bytes) = encoder.finish()?;
            Ok((
                RefEventCapsuleReport {
                    project,
                    snapshot,
                    event: selection.event,
                    transaction,
                    bytes,
                    objects: verified.objects,
                    receipts,
                },
                chosen,
            ))
        },
    )
}

struct StagedCapsule {
    // Close native handles before removing private staging on Windows.
    repo: Repository,
    _directory: TempDir,
    report: RefEventCapsuleReport,
    canonical: Vec<u8>,
}

fn stage(
    input: &Path,
    staging: &Path,
    project: ProjectId,
    snapshot: ContentId,
    event: ContentId,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<StagedCapsule> {
    let metadata = fs::symlink_metadata(input)?;
    if !metadata.is_file() {
        return Err(Error::Invalid(
            "event capsule requires a regular non-symlink file".into(),
        ));
    }
    if metadata.len() > limits.max_bytes {
        return Err(Error::Limit("event capsule bytes"));
    }
    if !fs::symlink_metadata(staging)?.is_dir() {
        return Err(Error::Invalid(
            "event capsule requires a real staging directory".into(),
        ));
    }
    let mut decoder = Decoder {
        inner: BufReader::new(File::open(input)?),
        hash: Sha256::new(),
        bytes: 0,
        limits,
        start,
    };
    let (profile, supplied_project, counts) = read_header(&mut decoder)?;
    require_scope(profile)?;
    if supplied_project != project {
        return Err(Error::Invalid(
            "reference event capsule project mismatch".into(),
        ));
    }
    if counts.base[1] != 0 || counts.ref_events != 1 {
        return Err(invalid(
            "event capsule requires exactly one event and no branches",
        ));
    }
    drop(decoder);
    let directory = crate::private_temp::directory(".bimv-event-capsule-", Some(staging))?;
    let (repo, backup) = Repository::restore_backup(
        input,
        directory.path().join("repository"),
        Some(snapshot),
        remaining(limits, start)?,
    )?;
    if backup.project != project {
        return Err(Error::Invalid(
            "restored event capsule project mismatch".into(),
        ));
    }
    let tx = repo.db.begin_read()?;
    require_scope(schema::read_profile(&tx)?)?;
    if tx.open_table(REFS)?.len()? != 0 {
        return Err(invalid("event capsule contains branch rows"));
    }
    let events = tx.open_table(REF_EVENTS)?;
    if events.len()? != 1 {
        return Err(invalid("event capsule contains a different event count"));
    }
    let (key, _) = events
        .first()?
        .ok_or_else(|| invalid("event capsule lost its event"))?;
    let transaction = TransactionId::from_bytes(
        key.value()
            .try_into()
            .map_err(|_| invalid("invalid event capsule transaction key"))?,
    );
    let selection = select(&tx, backup.project, transaction, limits)?;
    if selection.event != event {
        return Err(invalid("event capsule identity mismatch"));
    }
    let objects = tx.open_table(OBJECTS)?.len()?;
    let receipts = tx.open_table(TRANSACTIONS)?.len()?;
    verify_selection(
        &tx,
        backup.project,
        &selection,
        limits,
        start,
        |_, report| {
            if report.objects != objects || report.transactions != receipts {
                return Err(invalid("event capsule contains unrelated immutable rows"));
            }
            Ok(())
        },
    )?;
    drop(key);
    drop(events);
    drop(tx);
    Ok(StagedCapsule {
        repo,
        _directory: directory,
        canonical: selection.canonical,
        report: RefEventCapsuleReport {
            project: backup.project,
            snapshot,
            event,
            transaction,
            bytes: backup.bytes,
            objects,
            receipts,
        },
    })
}

fn prepare_capsule<T>(
    source: &Repository,
    temporary_parent: &Path,
    staging: &Path,
    transaction: TransactionId,
    limits: MaintenanceLimits,
    start: Instant,
    choose: impl FnOnce(&ReadTransaction, &redb::Table<'_, &'static [u8], &'static [u8]>) -> Result<T>,
) -> Result<(NamedTempFile, StagedCapsule, T)> {
    let mut temporary = NamedTempFile::new_in(temporary_parent)?;
    let (report, chosen) = {
        let tx = source.db.begin_read()?;
        let mut output = BufWriter::new(temporary.as_file_mut());
        let result = write_selection(
            &tx,
            source.project(),
            transaction,
            &mut output,
            limits,
            start,
            choose,
        )?;
        output.flush()?;
        result
    };
    temporary.as_file().sync_all()?;
    let verified = stage(
        temporary.path(),
        staging,
        source.project(),
        report.snapshot,
        report.event,
        limits,
        start,
    )?;
    Ok((temporary, verified, chosen))
}

impl Repository {
    /// Export one event with its dependency closure and verify the resulting
    /// archive in isolation before publishing the file.
    pub fn export_ref_event_capsule(
        &self,
        destination: &Path,
        staging: &Path,
        transaction: TransactionId,
        limits: MaintenanceLimits,
    ) -> Result<RefEventCapsuleReport> {
        let start = Instant::now();
        let parent = parent_of(destination);
        if !fs::symlink_metadata(parent)?.is_dir() {
            return Err(Error::Invalid(
                "event capsule requires a real output directory".into(),
            ));
        }
        let (temporary, verified, ()) =
            prepare_capsule(self, parent, staging, transaction, limits, start, |_, _| {
                Ok(())
            })?;
        let report = verified.report.clone();
        drop(verified);
        limits.deadline(start)?;
        temporary
            .persist_noclobber(destination)
            .map_err(|error| error.error)?;
        sync_directory(parent)?;
        Ok(report)
    }

    /// Retain a verified event and its immutable dependencies atomically.
    /// The recipient's local reference table is outside this writer.
    pub fn import_ref_event_capsule(
        &self,
        input: &Path,
        staging: &Path,
        snapshot: ContentId,
        event: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<RefEventImportReport> {
        let start = Instant::now();
        require_scope(schema::read_profile(&self.db.begin_read()?)?)?;
        let capsule = stage(
            input,
            staging,
            self.project(),
            snapshot,
            event,
            limits,
            start,
        )?;
        self.apply_ref_event_capsule(capsule, limits, start)
    }

    fn apply_ref_event_capsule(
        &self,
        capsule: StagedCapsule,
        limits: MaintenanceLimits,
        start: Instant,
    ) -> Result<RefEventImportReport> {
        let source = capsule.repo.db.begin_read()?;
        let mut target = self.db.begin_write()?;
        target.set_durability(Durability::Immediate)?;
        target.set_two_phase_commit(true);
        let profile = schema::write_profile(&target)?;
        require_scope(profile)?;
        if target
            .open_table(META)?
            .get("project")?
            .is_none_or(|v| v.value() != self.project().as_bytes())
        {
            return Err(invalid("reference event target project changed"));
        }
        let transaction = capsule.report.transaction;
        crate::ref_namespace::ensure_event_write(&target, profile, transaction)?;
        let event_key = transaction.as_bytes().as_slice();
        let replayed = {
            let events = target.open_table(REF_EVENTS)?;
            let existing = events.get(event_key)?;
            if existing
                .as_ref()
                .is_some_and(|row| row.value() != capsule.canonical)
            {
                return Err(Error::TransactionReused);
            }
            existing.is_some()
        };
        let mut objects_inserted = 0;
        let mut receipts_inserted = 0;
        {
            let mut objects = target.open_table(OBJECTS)?;
            for row in source.open_table(OBJECTS)?.iter()? {
                limits.deadline(start)?;
                let (key, value) = row?;
                if let Some(old) = objects.get(key.value())? {
                    if old.value() != value.value() {
                        return Err(invalid("event capsule object differs from retained bytes"));
                    }
                    continue;
                }
                if replayed {
                    return Err(invalid("retained event is missing a capsule dependency"));
                }
                objects.insert(key.value(), value.value())?;
                objects_inserted += 1;
            }
            let mut receipts = target.open_table(TRANSACTIONS)?;
            for row in source.open_table(TRANSACTIONS)?.iter()? {
                limits.deadline(start)?;
                let (key, value) = row?;
                let transaction = TransactionId::from_bytes(
                    key.value()
                        .try_into()
                        .map_err(|_| invalid("invalid capsule model transaction key"))?,
                );
                crate::ref_namespace::ensure_model_write(&target, profile, transaction)?;
                if let Some(old) = receipts.get(key.value())? {
                    if old.value() != value.value() {
                        return Err(Error::TransactionReused);
                    }
                    continue;
                }
                if replayed {
                    return Err(invalid("retained event is missing a capsule receipt"));
                }
                receipts.insert(key.value(), value.value())?;
                receipts_inserted += 1;
            }
        }
        if !replayed {
            target
                .open_table(REF_EVENTS)?
                .insert(event_key, capsule.canonical.as_slice())?;
            limits.deadline(start)?;
            target.commit()?;
        }
        Ok(RefEventImportReport {
            capsule: capsule.report,
            objects_inserted,
            receipts_inserted,
            replayed,
        })
    }
}
