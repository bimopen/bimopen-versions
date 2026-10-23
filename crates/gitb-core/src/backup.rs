// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical snapshot backup and restoration; not the authenticated sync protocol.
use crate::authority_store::{
    ACTIONS, ANCHORS, CONTROLS, MAX_ACTION_JSON_BYTES, MAX_CONTROL_JSON_BYTES,
};
use crate::credential_store::{
    ENROLLMENT_CHALLENGES, MAX_PROJECT_CREDENTIAL_JSON_BYTES, PROJECT_CREDENTIALS,
};
use crate::realization_store::{
    BRANCH_IDENTITIES, EDIT_DESCRIPTORS, EDIT_REALIZATIONS, EDIT_RESOURCES, REALIZATION_TX,
};
use crate::repository::{
    META, OBJECTS, REFS, TRANSACTIONS, branch_name, read_head, sync_directory,
};
use crate::verification::verify_snapshot;
use crate::{
    ContentId, Error, MaintenanceLimits, ProjectId, Repository, Result, VerificationReport,
};
use redb::{Durability, ReadableTable, ReadableTableMetadata};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Write},
    path::Path,
    time::Instant,
};

const MAGIC: &[u8; 8] = b"GBBACK\x01\0";
const MAGIC_V2: &[u8; 8] = b"GBBACK\x02\0";
const MAGIC_V3: &[u8; 8] = b"GBBACK\x03\0";
const MAGIC_V4: &[u8; 8] = b"GBBACK\x04\0";
const MAGIC_V5: &[u8; 8] = b"GBBACK\x05\0";
#[derive(Clone, Debug, Serialize)]
pub struct BackupReport {
    pub project: ProjectId,
    pub snapshot: ContentId,
    pub bytes: u64,
    pub verification: VerificationReport,
}
struct Encoder<'a, W> {
    inner: &'a mut W,
    hash: Sha256,
    bytes: u64,
    limits: MaintenanceLimits,
    start: Instant,
}
impl<W: Write> Encoder<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.limits.deadline(self.start)?;
        let next = self
            .bytes
            .checked_add(bytes.len() as u64)
            .ok_or(Error::Limit("backup bytes"))?;
        if next
            .checked_add(32)
            .is_none_or(|total| total > self.limits.max_bytes)
        {
            return Err(Error::Limit("backup bytes"));
        }
        self.inner.write_all(bytes)?;
        self.hash.update(bytes);
        self.bytes = next;
        Ok(())
    }
    fn finish(self) -> Result<(ContentId, u64)> {
        self.limits.deadline(self.start)?;
        let id = ContentId::from_bytes(self.hash.finalize().into());
        self.inner.write_all(id.as_bytes())?;
        Ok((id, self.bytes + 32))
    }
}
struct Decoder<R> {
    inner: R,
    hash: Sha256,
    bytes: u64,
    limits: MaintenanceLimits,
    start: Instant,
}
impl<R: Read> Decoder<R> {
    fn exact(&mut self, out: &mut [u8]) -> Result<()> {
        self.limits.deadline(self.start)?;
        let next = self
            .bytes
            .checked_add(out.len() as u64)
            .ok_or(Error::Limit("backup bytes"))?;
        if next
            .checked_add(32)
            .is_none_or(|total| total > self.limits.max_bytes)
        {
            return Err(Error::Limit("backup bytes"));
        }
        self.inner.read_exact(out)?;
        self.hash.update(&*out);
        self.bytes = next;
        Ok(())
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut out = [0; N];
        self.exact(&mut out)?;
        Ok(out)
    }
    fn integer(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.array()?))
    }
    fn field(&mut self, max: u64) -> Result<Vec<u8>> {
        let length = self.integer()?;
        if length > max
            || self
                .bytes
                .checked_add(length)
                .and_then(|n| n.checked_add(32))
                .is_none_or(|n| n > self.limits.max_bytes)
        {
            return Err(Error::Limit("backup field bytes"));
        }
        let count =
            usize::try_from(length).map_err(|_| Error::Limit("backup field address space"))?;
        let mut out = Vec::new();
        out.try_reserve_exact(count)
            .map_err(|_| Error::Limit("backup field allocation"))?;
        out.resize(count, 0);
        self.exact(&mut out)?;
        Ok(out)
    }
    fn finish(mut self) -> Result<(ContentId, u64)> {
        self.limits.deadline(self.start)?;
        let mut trailer = [0; 32];
        self.inner.read_exact(&mut trailer)?;
        let snapshot = ContentId::from_bytes(self.hash.finalize().into());
        if trailer != *snapshot.as_bytes() {
            return Err(Error::Integrity("backup checksum mismatch".into()));
        }
        let mut extra = [0; 1];
        if self.inner.read(&mut extra)? != 0 {
            return Err(Error::Integrity("trailing backup bytes".into()));
        }
        Ok((snapshot, self.bytes + 32))
    }
}
fn parent_of(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

impl Repository {
    /// Write a verified, pinned repository snapshot. The caller owns output
    /// flushing/durability. The checksum is integrity evidence, not a signature.
    pub fn write_backup(
        &self,
        output: &mut impl Write,
        limits: MaintenanceLimits,
    ) -> Result<BackupReport> {
        let start = Instant::now();
        let tx = self.db.begin_read()?;
        let verification = verify_snapshot(&tx, self.project, limits, start)?;
        let objects = tx.open_table(OBJECTS)?;
        let refs = tx.open_table(REFS)?;
        let transactions = tx.open_table(TRANSACTIONS)?;
        let mut encoder = Encoder {
            inner: output,
            hash: Sha256::new(),
            bytes: 0,
            limits,
            start,
        };
        let profile = crate::schema::read_profile(&tx)?;
        let journal = profile.has_journal();
        let realization = profile.has_realizations();
        let lifecycle = profile.has_credential_lifecycle();
        if profile.has_dag() {
            encoder.write(MAGIC_V5)?;
            encoder.write(&[profile.base_tag()])?;
        } else {
            encoder.write(if lifecycle {
                MAGIC_V4
            } else if realization {
                MAGIC_V3
            } else if journal {
                MAGIC_V2
            } else {
                MAGIC
            })?;
        }
        encoder.write(self.project.as_bytes())?;
        for count in [objects.len()?, refs.len()?, transactions.len()?] {
            encoder.write(&count.to_be_bytes())?;
        }
        if journal {
            for definition in [ANCHORS, CONTROLS, ACTIONS] {
                encoder.write(&tx.open_table(definition)?.len()?.to_be_bytes())?;
            }
        }
        if realization {
            encoder.write(&tx.open_table(BRANCH_IDENTITIES)?.len()?.to_be_bytes())?;
            for definition in [
                EDIT_DESCRIPTORS,
                EDIT_RESOURCES,
                EDIT_REALIZATIONS,
                REALIZATION_TX,
            ] {
                encoder.write(&tx.open_table(definition)?.len()?.to_be_bytes())?;
            }
        }
        if lifecycle {
            for definition in [PROJECT_CREDENTIALS, ENROLLMENT_CHALLENGES] {
                encoder.write(&tx.open_table(definition)?.len()?.to_be_bytes())?;
            }
        }
        for row in objects.iter()? {
            let (id, value) = row?;
            encoder.write(id.value())?;
            encoder.write(&(value.value().len() as u64).to_be_bytes())?;
            encoder.write(value.value())?;
        }
        for row in refs.iter()? {
            let (name, head) = row?;
            encoder.write(&(name.value().len() as u64).to_be_bytes())?;
            encoder.write(name.value().as_bytes())?;
            match read_head(head.value())? {
                None => encoder.write(&[0])?,
                Some(id) => {
                    encoder.write(&[1])?;
                    encoder.write(id.as_bytes())?;
                }
            }
        }
        for row in transactions.iter()? {
            let (id, receipt) = row?;
            encoder.write(id.value())?;
            encoder.write(receipt.value())?;
        }
        if journal {
            for definition in [ANCHORS, CONTROLS, ACTIONS] {
                let table = tx.open_table(definition)?;
                for row in table.iter()? {
                    let (key, value) = row?;
                    encoder.write(&(key.value().len() as u64).to_be_bytes())?;
                    encoder.write(key.value())?;
                    encoder.write(&(value.value().len() as u64).to_be_bytes())?;
                    encoder.write(value.value())?;
                }
            }
        }
        if realization {
            for row in tx.open_table(BRANCH_IDENTITIES)?.iter()? {
                let (key, value) = row?;
                encoder.write(&(key.value().len() as u64).to_be_bytes())?;
                encoder.write(key.value().as_bytes())?;
                encoder.write(&(value.value().len() as u64).to_be_bytes())?;
                encoder.write(value.value())?;
            }
            for definition in [
                EDIT_DESCRIPTORS,
                EDIT_RESOURCES,
                EDIT_REALIZATIONS,
                REALIZATION_TX,
            ] {
                for row in tx.open_table(definition)?.iter()? {
                    let (key, value) = row?;
                    encoder.write(&(key.value().len() as u64).to_be_bytes())?;
                    encoder.write(key.value())?;
                    encoder.write(&(value.value().len() as u64).to_be_bytes())?;
                    encoder.write(value.value())?;
                }
            }
        }
        if lifecycle {
            for definition in [PROJECT_CREDENTIALS, ENROLLMENT_CHALLENGES] {
                for row in tx.open_table(definition)?.iter()? {
                    let (key, value) = row?;
                    encoder.write(&(key.value().len() as u64).to_be_bytes())?;
                    encoder.write(key.value())?;
                    encoder.write(&(value.value().len() as u64).to_be_bytes())?;
                    encoder.write(value.value())?;
                }
            }
        }
        let (snapshot, bytes) = encoder.finish()?;
        Ok(BackupReport {
            project: self.project,
            snapshot,
            bytes,
            verification,
        })
    }
    /// Create a new complete backup file without replacing an existing file.
    pub fn export_backup(
        &self,
        path: impl AsRef<Path>,
        limits: MaintenanceLimits,
    ) -> Result<BackupReport> {
        let path = path.as_ref();
        let parent = parent_of(path);
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        let report = {
            let mut output = BufWriter::new(temporary.as_file_mut());
            let report = self.write_backup(&mut output, limits)?;
            output.flush()?;
            report
        };
        temporary.as_file().sync_all()?;
        temporary
            .persist_noclobber(path)
            .map_err(|e| Error::Io(e.error))?;
        sync_directory(parent)?;
        Ok(report)
    }
    /// Restore into a new directory only. The archive never supplies filesystem
    /// paths. Verify in isolated staging before publishing the database.
    pub fn restore_backup(
        source: impl AsRef<Path>,
        destination: impl AsRef<Path>,
        expected_snapshot: Option<ContentId>,
        limits: MaintenanceLimits,
    ) -> Result<(Self, BackupReport)> {
        let source = source.as_ref();
        let destination = destination.as_ref();
        let parent = parent_of(destination);
        let start = Instant::now();
        if destination.try_exists()? {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "restore destination already exists",
            )));
        }
        let input = File::open(source)?;
        let metadata = input.metadata()?;
        if !metadata.is_file() {
            return Err(Error::Invalid(
                "backup source must be a regular file".into(),
            ));
        }
        if metadata.len() > limits.max_bytes {
            return Err(Error::Limit("backup bytes"));
        }
        let mut decoder = Decoder {
            inner: BufReader::new(input),
            hash: Sha256::new(),
            bytes: 0,
            limits,
            start,
        };
        let magic = decoder.array::<8>()?;
        let profile = if magic == *MAGIC_V5 {
            crate::schema::Profile::dag_from_tag(decoder.array::<1>()?[0])?
        } else if magic == *MAGIC_V4 {
            crate::schema::Profile::CredentialLifecycle
        } else if magic == *MAGIC_V3 {
            crate::schema::Profile::Realization
        } else if magic == *MAGIC_V2 {
            crate::schema::Profile::Journal
        } else if magic == *MAGIC {
            crate::schema::Profile::Draft
        } else {
            return Err(Error::Integrity("unsupported backup profile".into()));
        };
        let lifecycle = profile.has_credential_lifecycle();
        let realization = profile.has_realizations();
        let journal = profile.has_journal();
        let project = ProjectId::from_bytes(decoder.array()?);
        let (objects, branches, transactions) =
            (decoder.integer()?, decoder.integer()?, decoder.integer()?);
        let audit_counts = if journal {
            [decoder.integer()?, decoder.integer()?, decoder.integer()?]
        } else {
            [0; 3]
        };
        let realized_counts = if realization {
            [
                decoder.integer()?,
                decoder.integer()?,
                decoder.integer()?,
                decoder.integer()?,
                decoder.integer()?,
            ]
        } else {
            [0; 5]
        };
        let credential_counts = if lifecycle {
            [decoder.integer()?, decoder.integer()?]
        } else {
            [0; 2]
        };
        let object_records = [
            objects,
            audit_counts[1],
            audit_counts[2],
            realized_counts[1],
            realized_counts[2],
            realized_counts[3],
            credential_counts[0],
        ]
        .into_iter()
        .try_fold(0u64, |n, k| {
            n.checked_add(k)
                .ok_or(Error::Limit("backup combined objects"))
        })?;
        let branch_records = branches
            .checked_add(audit_counts[0])
            .and_then(|n| n.checked_add(realized_counts[0]))
            .ok_or(Error::Limit("backup combined branches"))?;
        let transaction_rows = [
            transactions,
            audit_counts[2],
            realized_counts[3],
            realized_counts[4],
            credential_counts[1],
        ]
        .into_iter()
        .try_fold(0u64, |n, k| {
            n.checked_add(k)
                .ok_or(Error::Limit("backup combined transactions"))
        })?;
        limits.counts(object_records, branch_records, transaction_rows)?;
        let staging = crate::private_temp::directory(".gitb-restore-", Some(parent))?;
        let repo = Repository::create(staging.path().join("repository"), project)?;
        let mut tx = repo.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        {
            let mut table = tx.open_table(OBJECTS)?;
            let mut previous = None;
            for _ in 0..objects {
                let id = ContentId::from_bytes(decoder.array()?);
                if previous.is_some_and(|p| p >= id) {
                    return Err(Error::Integrity("backup object order or duplicate".into()));
                }
                previous = Some(id);
                let value = decoder.field(limits.max_object_bytes)?;
                if ContentId::hash(&value) != id {
                    return Err(Error::Integrity("backup object hash mismatch".into()));
                }
                table.insert(id.as_bytes().as_slice(), value.as_slice())?;
            }
        }
        {
            let mut refs = tx.open_table(REFS)?;
            refs.remove("main")?;
            let mut previous: Option<String> = None;
            for _ in 0..branches {
                let name = String::from_utf8(decoder.field(128)?)
                    .map_err(|_| Error::Integrity("backup branch is not UTF-8".into()))?;
                branch_name(&name)
                    .map_err(|_| Error::Integrity("invalid backup branch name".into()))?;
                if previous.as_ref().is_some_and(|p| p >= &name) {
                    return Err(Error::Integrity("backup branch order or duplicate".into()));
                }
                let tag = decoder.array::<1>()?[0];
                match tag {
                    0 => {
                        refs.insert(name.as_str(), &[][..])?;
                    }
                    1 => {
                        let id = decoder.array::<32>()?;
                        refs.insert(name.as_str(), id.as_slice())?;
                    }
                    _ => return Err(Error::Integrity("invalid backup branch tag".into())),
                }
                previous = Some(name);
            }
        }
        {
            let mut table = tx.open_table(TRANSACTIONS)?;
            let mut previous = None;
            for _ in 0..transactions {
                let id = decoder.array::<16>()?;
                if previous.is_some_and(|p| p >= id) {
                    return Err(Error::Integrity(
                        "backup transaction order or duplicate".into(),
                    ));
                }
                previous = Some(id);
                table.insert(id.as_slice(), decoder.array::<64>()?.as_slice())?;
            }
        }
        tx.open_table(META)?.insert("format", profile.marker())?;
        if journal {
            for (definition, count, key_len) in [
                (ANCHORS, audit_counts[0], 16),
                (CONTROLS, audit_counts[1], 24),
                (ACTIONS, audit_counts[2], 32),
            ] {
                let mut table = tx.open_table(definition)?;
                let mut previous: Option<Vec<u8>> = None;
                for _ in 0..count {
                    let key = decoder.field(key_len)?;
                    if key.len() as u64 != key_len || previous.as_ref().is_some_and(|p| p >= &key) {
                        return Err(Error::Integrity(
                            "invalid authority row key or order".into(),
                        ));
                    }
                    let value_bound = match key_len {
                        16 => limits.max_object_bytes.min(32),
                        24 => limits.max_object_bytes.min(MAX_CONTROL_JSON_BYTES as u64),
                        _ => limits.max_object_bytes.min(MAX_ACTION_JSON_BYTES as u64),
                    };
                    let value = decoder.field(value_bound)?;
                    if key_len == 16 && value.len() != 32 {
                        return Err(Error::Integrity("invalid authority anchor bytes".into()));
                    }
                    table.insert(key.as_slice(), value.as_slice())?;
                    previous = Some(key);
                }
            }
        }
        if realization {
            let mut bindings = tx.open_table(BRANCH_IDENTITIES)?;
            let mut previous: Option<String> = None;
            for _ in 0..realized_counts[0] {
                let name = String::from_utf8(decoder.field(128)?)
                    .map_err(|_| Error::Integrity("invalid branch identity text".into()))?;
                branch_name(&name)
                    .map_err(|_| Error::Integrity("invalid branch identity name".into()))?;
                if previous.as_ref().is_some_and(|p| p >= &name) {
                    return Err(Error::Integrity("unordered branch identity rows".into()));
                }
                let value = decoder.field(32)?;
                if value.len() != 32 {
                    return Err(Error::Integrity("invalid branch identity value".into()));
                }
                bindings.insert(name.as_str(), value.as_slice())?;
                previous = Some(name);
            }
            drop(bindings);
            for (definition, count, key_len, value_cap) in [
                (
                    EDIT_DESCRIPTORS,
                    realized_counts[1],
                    32,
                    limits.max_descriptor_bytes.min(32 * 1024 * 1024),
                ),
                (
                    EDIT_RESOURCES,
                    realized_counts[2],
                    32,
                    limits.max_resource_bytes.min(16 * 1024 * 1024 + 128),
                ),
                (
                    EDIT_REALIZATIONS,
                    realized_counts[3],
                    32,
                    limits.max_object_bytes.min(4096),
                ),
                (REALIZATION_TX, realized_counts[4], 16, 32),
            ] {
                let mut table = tx.open_table(definition)?;
                let mut previous: Option<Vec<u8>> = None;
                for _ in 0..count {
                    let key = decoder.field(key_len)?;
                    if key.len() as u64 != key_len || previous.as_ref().is_some_and(|p| p >= &key) {
                        return Err(Error::Integrity(
                            "invalid signed realization key or row order".into(),
                        ));
                    }
                    let value = decoder.field(value_cap)?;
                    if key_len == 16 && value.len() != 32 {
                        return Err(Error::Integrity(
                            "invalid realization transaction binding".into(),
                        ));
                    }
                    table.insert(key.as_slice(), value.as_slice())?;
                    previous = Some(key);
                }
            }
        }
        if lifecycle {
            for (definition, count, value_cap, exact_length) in [
                (
                    PROJECT_CREDENTIALS,
                    credential_counts[0],
                    limits
                        .max_object_bytes
                        .min(MAX_PROJECT_CREDENTIAL_JSON_BYTES as u64),
                    None,
                ),
                (
                    ENROLLMENT_CHALLENGES,
                    credential_counts[1],
                    limits.max_object_bytes.min(32),
                    Some(32),
                ),
            ] {
                let mut table = tx.open_table(definition)?;
                let mut previous: Option<Vec<u8>> = None;
                for _ in 0..count {
                    let key = decoder.field(32)?;
                    if key.len() != 32 || previous.as_ref().is_some_and(|p| p >= &key) {
                        return Err(Error::Integrity(
                            "invalid credential lifecycle key or row order".into(),
                        ));
                    }
                    let value = decoder.field(value_cap)?;
                    if exact_length.is_some_and(|length| value.len() != length) {
                        return Err(Error::Integrity(
                            "invalid enrollment challenge receipt".into(),
                        ));
                    }
                    table.insert(key.as_slice(), value.as_slice())?;
                    previous = Some(key);
                }
            }
        }
        let (snapshot, bytes) = decoder.finish()?;
        if expected_snapshot.is_some_and(|expected| expected != snapshot) {
            return Err(Error::Integrity(
                "backup does not match the expected checkpoint".into(),
            ));
        }
        tx.commit()?;
        let remaining = limits
            .max_duration
            .checked_sub(start.elapsed())
            .ok_or(Error::Limit("maintenance duration"))?;
        let verification = repo.verify(MaintenanceLimits {
            max_duration: remaining,
            ..limits
        })?;
        drop(repo);
        publish_closed_repository(&staging.path().join("repository"), destination)?;
        Ok((
            Repository::open(destination)?,
            BackupReport {
                project,
                snapshot,
                bytes,
                verification,
            },
        ))
    }
}

/// Publish a closed, complete container without replacing any destination.
/// Guard evidence arrives first; the database is the final visible component.
/// A failed publication is uncertain and leaves destination
/// evidence rather than claiming no state could have become visible.
pub(crate) fn publish_closed_repository(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir(destination)?;
    let publish: Result<()> = (|| {
        fs::rename(
            source.join(".gitb-storage"),
            destination.join(".gitb-storage"),
        )?;
        fs::rename(
            source.join("repository.redb"),
            destination.join("repository.redb"),
        )?;
        sync_directory(destination)?;
        sync_directory(parent_of(destination))?;
        Ok(())
    })();
    publish.map_err(|error| {
        Error::StorageUncertain(format!(
            "repository publication requires inspection: {error}"
        ))
    })
}
