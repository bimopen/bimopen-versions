// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A protected redo witness prevents redb's alternate valid header slot from
//! silently selecting an earlier acknowledged host checkpoint. The latest
//! intended delta is durable before the database commit. Reopen either verifies
//! its postimages or conservatively replays its exact preimage-matched delta.
use super::*;
use std::io::{Read, Write};
use std::sync::atomic::Ordering;

const MAX_WITNESS_BYTES: usize = 32 * 1_024 * 1_024;
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum RowKey {
    Pin(ProjectId, DomainId),
    Pending(ProjectId),
    Receipt(ContentId),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Row {
    Pin(TrustPinRecord),
    Pending(Box<PendingIntent>),
    Receipt(CompletionReceipt),
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Delta {
    key: RowKey,
    before: Option<Row>,
    after: Option<Row>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Witness {
    profile: u16,
    store: ContentId,
    prior: u64,
    next: u64,
    changes: Vec<Delta>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    witness: Witness,
    checksum: ContentId,
}

pub(super) fn read_identity(
    table: &impl ReadableTable<&'static str, &'static [u8]>,
) -> Result<ContentId> {
    let bytes = table
        .get("identity")
        .map_err(storage)?
        .ok_or(Error::Integrity("missing store identity"))?;
    Ok(ContentId::from_bytes(
        bytes
            .value()
            .try_into()
            .map_err(|_| Error::Integrity("invalid store identity"))?,
    ))
}
fn checksum(witness: &Witness) -> Result<ContentId> {
    let mut bytes = b"gitb/host-trust/redo-witness/v1\0".to_vec();
    bytes.extend_from_slice(&encode(witness, MAX_WITNESS_BYTES)?);
    Ok(ContentId::hash(&bytes))
}
fn validate(witness: &Witness) -> Result<()> {
    if witness.profile != 1
        || witness.changes.len() > MAX_OPERATION_DOMAINS + 2
        || !(witness.next == 0 && witness.prior == 0 && witness.changes.is_empty()
            || witness.prior.checked_add(1) == Some(witness.next) && !witness.changes.is_empty())
    {
        return Err(Error::Integrity("invalid redo witness header"));
    }
    let mut keys = BTreeSet::new();
    for change in &witness.changes {
        if !keys.insert(&change.key) || change.before == change.after {
            return Err(Error::Integrity("duplicate or empty redo delta"));
        }
        if let Some(row) = &change.before {
            validate_row(&change.key, row)?;
        }
        if let Some(row) = &change.after {
            validate_row(&change.key, row)?;
        }
    }
    Ok(())
}
fn validate_row(key: &RowKey, row: &Row) -> Result<()> {
    match (key, row) {
        (RowKey::Pin(project, domain), Row::Pin(record)) => {
            decode_pin(&pin_key(*project, *domain), &record.canonical_bytes()?)?;
        }
        (RowKey::Pending(project), Row::Pending(intent)) => {
            decode_pending(*project, &encode(intent, MAX_PENDING_BYTES)?)?;
        }
        (RowKey::Receipt(id), Row::Receipt(receipt)) => {
            validate_receipt(*id, receipt)?;
        }
        _ => return Err(Error::Integrity("redo row type mismatch")),
    }
    Ok(())
}
pub(super) fn read(path: &Path) -> Result<Witness> {
    let file = protection::open_file(&path.join(WITNESS_NAME))?;
    let mut bytes = Vec::new();
    file.take(MAX_WITNESS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let envelope: Envelope = decode(&bytes, MAX_WITNESS_BYTES)?;
    validate(&envelope.witness)?;
    if envelope.checksum != checksum(&envelope.witness)? {
        return Err(Error::Integrity("redo witness checksum mismatch"));
    }
    Ok(envelope.witness)
}
fn persist(path: &Path, witness: Witness) -> Result<()> {
    validate(&witness)?;
    let checksum = checksum(&witness)?;
    let bytes = encode(&Envelope { witness, checksum }, MAX_WITNESS_BYTES)?;
    let temporary = tempfile::NamedTempFile::new_in(path)?;
    // The parent is already protected; the temporary file inherits its private
    // ACL on Windows and tempfile uses owner-only mode on Unix.
    protection::validate_temporary(temporary.path())?;
    temporary.as_file().write_all(&bytes)?;
    temporary.as_file().sync_all()?;
    #[cfg(not(windows))]
    temporary
        .persist(path.join(WITNESS_NAME))
        .map_err(|error| error.error)?;
    #[cfg(windows)]
    {
        let (file, temporary_path) = temporary.keep().map_err(|error| error.error)?;
        drop(file);
        let target = path.join(WITNESS_NAME);
        let result = atomicwrites::replace_atomic(&temporary_path, &target);
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary_path);
            return Err(Error::Protection("durable witness replacement failed"));
        }
    }
    protection::sync_directory(path)?;
    Ok(())
}
pub(super) fn write_initial(path: &Path, store: ContentId) -> Result<()> {
    persist(
        path,
        Witness {
            profile: 1,
            store,
            prior: 0,
            next: 0,
            changes: Vec::new(),
        },
    )
}

impl RowKey {
    fn read(&self, tx: &redb::ReadTransaction) -> Result<Option<Row>> {
        match self {
            Self::Pin(project, domain) => tx
                .open_table(PINS)
                .map_err(storage)?
                .get(pin_key(*project, *domain).as_slice())
                .map_err(storage)?
                .map(|value| parse(self, value.value()))
                .transpose(),
            Self::Pending(project) => tx
                .open_table(PENDING)
                .map_err(storage)?
                .get(project.as_bytes().as_slice())
                .map_err(storage)?
                .map(|value| parse(self, value.value()))
                .transpose(),
            Self::Receipt(id) => tx
                .open_table(RECEIPTS)
                .map_err(storage)?
                .get(id.as_bytes().as_slice())
                .map_err(storage)?
                .map(|value| parse(self, value.value()))
                .transpose(),
        }
    }
    fn read_write(&self, tx: &redb::WriteTransaction) -> Result<Option<Row>> {
        match self {
            Self::Pin(project, domain) => tx
                .open_table(PINS)
                .map_err(storage)?
                .get(pin_key(*project, *domain).as_slice())
                .map_err(storage)?
                .map(|value| parse(self, value.value()))
                .transpose(),
            Self::Pending(project) => tx
                .open_table(PENDING)
                .map_err(storage)?
                .get(project.as_bytes().as_slice())
                .map_err(storage)?
                .map(|value| parse(self, value.value()))
                .transpose(),
            Self::Receipt(id) => tx
                .open_table(RECEIPTS)
                .map_err(storage)?
                .get(id.as_bytes().as_slice())
                .map_err(storage)?
                .map(|value| parse(self, value.value()))
                .transpose(),
        }
    }
    fn set(&self, tx: &redb::WriteTransaction, row: &Option<Row>) -> Result<()> {
        let bytes = row
            .as_ref()
            .map(|row| match row {
                Row::Pin(record) => record.canonical_bytes().map_err(Error::from),
                Row::Pending(intent) => encode(intent, MAX_PENDING_BYTES),
                Row::Receipt(receipt) => encode(receipt, MAX_PENDING_BYTES),
            })
            .transpose()?;
        match self {
            Self::Pin(project, domain) => set(
                &mut tx.open_table(PINS).map_err(storage)?,
                pin_key(*project, *domain).as_slice(),
                bytes.as_deref(),
            ),
            Self::Pending(project) => set(
                &mut tx.open_table(PENDING).map_err(storage)?,
                project.as_bytes().as_slice(),
                bytes.as_deref(),
            ),
            Self::Receipt(id) => set(
                &mut tx.open_table(RECEIPTS).map_err(storage)?,
                id.as_bytes().as_slice(),
                bytes.as_deref(),
            ),
        }
    }
}
fn parse(key: &RowKey, bytes: &[u8]) -> Result<Row> {
    let row = match key {
        RowKey::Pin(project, domain) => Row::Pin(
            decode_pin(&pin_key(*project, *domain), bytes)?
                .record()
                .clone(),
        ),
        RowKey::Pending(project) => Row::Pending(Box::new(decode_pending(*project, bytes)?)),
        RowKey::Receipt(id) => {
            let receipt = decode(bytes, MAX_PENDING_BYTES)?;
            validate_receipt(*id, &receipt)?;
            Row::Receipt(receipt)
        }
    };
    Ok(row)
}
fn set(table: &mut redb::Table<&[u8], &[u8]>, key: &[u8], value: Option<&[u8]>) -> Result<()> {
    if let Some(bytes) = value {
        table.insert(key, bytes).map_err(storage)?;
    } else {
        table.remove(key).map_err(storage)?;
    }
    Ok(())
}

impl StoreGuard {
    pub(super) fn check_health(&self) -> Result<()> {
        if self.poisoned.load(Ordering::SeqCst) {
            Err(Error::Integrity(
                "uncertain host commit; close and reopen to reconcile durable witness",
            ))
        } else {
            Ok(())
        }
    }
    pub(super) fn commit(&self, tx: redb::WriteTransaction, keys: Vec<RowKey>) -> Result<()> {
        self.check_health()?;
        let prior = self.db.begin_read().map_err(storage)?;
        let before = read_generation(&prior.open_table(META).map_err(storage)?)?;
        let after = read_generation(&tx.open_table(META).map_err(storage)?)?;
        let identity = read_identity(&tx.open_table(META).map_err(storage)?)?;
        let mut changes = Vec::new();
        for key in keys.into_iter().collect::<BTreeSet<_>>() {
            let before = key.read(&prior)?;
            let after = key.read_write(&tx)?;
            if before != after {
                changes.push(Delta { key, before, after });
            }
        }
        let witness = Witness {
            profile: 1,
            store: identity,
            prior: before,
            next: after,
            changes,
        };
        validate(&witness)?;
        self.poisoned.store(true, Ordering::SeqCst);
        // Any later failure is uncertain and leaves the independently durable
        // intended delta available for conservative recovery on a fresh guard.
        persist(&self.path, witness)?;
        #[cfg(test)]
        fault::hit(fault::Phase::AfterWitness)?;
        tx.commit().map_err(storage)?;
        #[cfg(test)]
        fault::hit(fault::Phase::AfterDatabase)?;
        self.poisoned.store(false, Ordering::SeqCst);
        Ok(())
    }
    pub(super) fn reconcile(&self, witness: Witness) -> Result<()> {
        let tx = self.db.begin_read().map_err(storage)?;
        let meta = tx.open_table(META).map_err(storage)?;
        let generation = read_generation(&meta)?;
        if read_identity(&meta)? != witness.store {
            return Err(Error::Integrity(
                "store identity differs from durable redo witness",
            ));
        }
        if generation == witness.next {
            for change in &witness.changes {
                if change.key.read(&tx)? != change.after {
                    return Err(Error::Integrity(
                        "committed row differs from durable witness",
                    ));
                }
            }
            return Ok(());
        }
        if generation != witness.prior {
            return Err(Error::Integrity(
                "database generation is outside durable witness",
            ));
        }
        for change in &witness.changes {
            if change.key.read(&tx)? != change.before {
                return Err(Error::Integrity("redo preimage mismatch"));
            }
        }
        drop(meta);
        drop(tx);
        let mut tx = self.db.begin_write().map_err(storage)?;
        tx.set_durability(redb::Durability::Immediate)
            .map_err(storage)?;
        tx.set_two_phase_commit(true);
        for change in &witness.changes {
            change.key.set(&tx, &change.after)?;
        }
        tx.open_table(META)
            .map_err(storage)?
            .insert("generation", witness.next.to_be_bytes().as_slice())
            .map_err(storage)?;
        tx.commit().map_err(storage)?;
        self.validate_schema()?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod fault {
    use super::*;
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Phase {
        AfterWitness,
        AfterDatabase,
    }
    thread_local! {static FAULT:std::cell::Cell<Option<(Phase,usize,bool)>>=const{std::cell::Cell::new(None)};}
    pub(crate) fn set(phase: Phase, exit: bool) {
        set_after(phase, 0, exit);
    }
    pub(crate) fn set_after(phase: Phase, skip: usize, exit: bool) {
        FAULT.set(Some((phase, skip, exit)));
    }
    pub(crate) fn hit(phase: Phase) -> Result<()> {
        if let Some((expected, skip, exit)) = FAULT.get()
            && phase == expected
        {
            if skip > 0 {
                FAULT.set(Some((expected, skip - 1, exit)));
                return Ok(());
            }
            FAULT.set(None);
            if exit {
                std::process::exit(86);
            }
            return Err(Error::Io(std::io::Error::other(
                "injected host durability failure",
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitb_core::identity::{
        crypto::{MemorySigner, Signer},
        trust::TRUST_PROFILE,
    };
    use std::fs;
    fn fixture() -> (tempfile::TempDir, TrustStore) {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let store = TrustStore::create_new(dir.path().join("trust")).unwrap();
        (dir, store)
    }
    fn enrollment(domain: u8) -> TrustEnrollment {
        TrustEnrollment {
            profile: TRUST_PROFILE,
            project: ProjectId::from_bytes([1; 16]),
            domain: DomainId::from_bytes([domain; 16]),
            root: MemorySigner::from_seed([9; 32]).public_key(),
        }
    }
    fn bootstrap(guard: &StoreGuard, domain: u8) -> TrustPin {
        let value = enrollment(domain);
        guard
            .bootstrap(&value, value.fingerprint(), value.digest().unwrap())
            .unwrap()
    }
    #[test]
    fn flipped_primary_selector_cannot_lose_acknowledged_pin() {
        let (_dir, store) = fixture();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "witness::tests::crash_worker"])
            .env("GITB_TRUST_CRASH_STORE", store.path())
            .env("GITB_TRUST_CRASH_PHASE", "selector")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(86),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // Abrupt process exit preserves the acknowledged on-disk image while
        // releasing mandatory Windows byte-range locks before external reads.
        let value = enrollment(2);
        let latest = value
            .confirm(value.fingerprint(), value.digest().unwrap())
            .unwrap();
        let mut crash_image = fs::read(store.path().join(FILE_NAME)).unwrap();
        // A single unchecksummed primary-selector bit can make redb select the
        // older valid commit even with two-phase commit. The external witness
        // replays only the exact intended delta, not arbitrary repository data.
        crash_image[9] ^= 1;
        fs::write(store.path().join(FILE_NAME), crash_image).unwrap();
        if let Ok(reopened) = store.guard() {
            assert_eq!(
                reopened.pin(latest.project(), latest.domain()).unwrap(),
                latest
            );
            assert_eq!(reopened.generation().unwrap(), 2);
        }
    }
    #[test]
    fn previous_valid_database_snapshot_is_rolled_forward_from_witness() {
        let (_dir, store) = fixture();
        let guard = store.guard().unwrap();
        bootstrap(&guard, 1);
        drop(guard);
        let prior = fs::read(store.path().join(FILE_NAME)).unwrap();
        let guard = store.guard().unwrap();
        let latest = bootstrap(&guard, 2);
        drop(guard);
        fs::write(store.path().join(FILE_NAME), prior).unwrap();
        let reopened = store.guard().unwrap();
        assert_eq!(
            reopened.pin(latest.project(), latest.domain()).unwrap(),
            latest
        );
        assert_eq!(reopened.generation().unwrap(), 2);
    }
    #[test]
    fn snapshot_older_than_latest_redo_preimage_is_refused() {
        let (_dir, store) = fixture();
        let initial = fs::read(store.path().join(FILE_NAME)).unwrap();
        let guard = store.guard().unwrap();
        bootstrap(&guard, 1);
        bootstrap(&guard, 2);
        drop(guard);
        fs::write(store.path().join(FILE_NAME), initial).unwrap();
        assert!(store.guard().is_err());
    }
    #[test]
    fn witness_is_independent_required_and_checksum_checked() {
        let (_dir, store) = fixture();
        let witness = store.path().join(WITNESS_NAME);
        let bytes = fs::read(&witness).unwrap();
        fs::remove_file(&witness).unwrap();
        assert!(store.guard().is_err());
        assert!(!witness.exists());
        fs::write(&witness, &bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&witness, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        value["checksum"] = serde_json::json!(ContentId::from_bytes([99; 32]));
        fs::write(&witness, serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(store.guard().is_err());
    }
    #[test]
    fn durable_intent_before_failed_db_commit_rolls_forward_without_reset() {
        let (_dir, store) = fixture();
        let guard = store.guard().unwrap();
        let enrollment = enrollment(7);
        let pin = enrollment
            .confirm(enrollment.fingerprint(), enrollment.digest().unwrap())
            .unwrap();
        let delta = Delta {
            key: RowKey::Pin(pin.project(), pin.domain()),
            before: None,
            after: Some(Row::Pin(pin.record().clone())),
        };
        let tx = guard.db.begin_read().unwrap();
        let identity = read_identity(&tx.open_table(META).unwrap()).unwrap();
        drop(tx);
        persist(
            store.path(),
            Witness {
                profile: 1,
                store: identity,
                prior: 0,
                next: 1,
                changes: vec![delta],
            },
        )
        .unwrap();
        // Equivalent to process termination after durable witness publication and
        // before the database transaction commits. No model mutation is replayed.
        drop(guard);
        let reopened = store.guard().unwrap();
        assert_eq!(reopened.pin(pin.project(), pin.domain()).unwrap(), pin);
        assert_eq!(reopened.generation().unwrap(), 1);
    }
    #[test]
    fn wrong_store_identity_and_postimage_corruption_fail_closed() {
        let (_dir, store) = fixture();
        let guard = store.guard().unwrap();
        let pin = bootstrap(&guard, 1);
        let tx = guard.db.begin_write().unwrap();
        tx.open_table(PINS)
            .unwrap()
            .remove(pin_key(pin.project(), pin.domain()).as_slice())
            .unwrap();
        tx.commit().unwrap();
        drop(guard);
        assert!(store.guard().is_err());
        let (_other, other) = fixture();
        let bytes = fs::read(other.path().join(WITNESS_NAME)).unwrap();
        fs::write(store.path().join(WITNESS_NAME), bytes).unwrap();
        assert!(store.guard().is_err());
    }
    #[test]
    fn uncertain_commit_poisoned_guard_requires_reopen_and_retains_intent() {
        for phase in [fault::Phase::AfterWitness, fault::Phase::AfterDatabase] {
            let (_dir, store) = fixture();
            let guard = store.guard().unwrap();
            let value = enrollment(7);
            fault::set(phase, false);
            assert!(
                guard
                    .bootstrap(&value, value.fingerprint(), value.digest().unwrap())
                    .is_err()
            );
            assert!(guard.generation().is_err());
            assert!(guard.pin(value.project, value.domain).is_err());
            drop(guard);
            let reopened = store.guard().unwrap();
            assert_eq!(
                reopened.pin(value.project, value.domain).unwrap().root(),
                value.root
            );
            assert_eq!(reopened.generation().unwrap(), 1);
        }
    }
    #[test]
    fn process_exit_at_both_commit_boundaries_recovers_exact_confirmed_pin() {
        for phase in ["witness", "database"] {
            let (_dir, store) = fixture();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "witness::tests::crash_worker"])
                .env("GITB_TRUST_CRASH_STORE", store.path())
                .env("GITB_TRUST_CRASH_PHASE", phase)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(86),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let value = enrollment(7);
            assert_eq!(
                store.pin(value.project, value.domain).unwrap().root(),
                value.root
            );
            assert_eq!(store.guard().unwrap().generation().unwrap(), 1);
        }
    }
    #[test]
    #[ignore = "invoked by process-exit durability parent"]
    fn crash_worker() {
        let path =
            std::env::var_os("GITB_TRUST_CRASH_STORE").expect("parent supplies isolated store");
        let phase = std::env::var("GITB_TRUST_CRASH_PHASE").unwrap();
        let store = TrustStore::open_existing(path).unwrap();
        let guard = store.guard().unwrap();
        if phase == "selector" {
            bootstrap(&guard, 1);
            bootstrap(&guard, 2);
            // Deliberately skip all guard/database destructors after two
            // acknowledged commits; the parent inspects this crash image.
            std::process::exit(86);
        }
        fault::set(
            if phase == "witness" {
                fault::Phase::AfterWitness
            } else {
                fault::Phase::AfterDatabase
            },
            true,
        );
        bootstrap(&guard, 7);
        panic!("crash boundary was not reached");
    }
}
