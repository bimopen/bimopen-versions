// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent local commit floors and retained recovery evidence.
//!
//! Floors bind canonical sequential deltas and logical table counts, not Merkle
//! membership proofs or civil identity. Trusted repository directories are a
//! caller precondition. Rolling back the database and every independent witness
//! together cannot be detected here. No function automatically replays a delta.
use crate::{
    ContentId, Error, NodeId, ProjectId, Result,
    storage_delta::{self, DeltaReport, MutationLimits},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

const MAX_JSON_BYTES: u64 = 64 * 1024;
const MAX_REDO_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const ROOT_NAME: &str = ".bimv-storage";
const WITNESS_NAME: &str = "witness.json";
const FLOOR_DOMAIN: &[u8] = b"bimv/storage-floor/v1\0";
const WITNESS_DOMAIN: &[u8] = b"bimv/storage-witness/v1\0";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TableCount {
    pub name: String,
    pub rows: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Floor {
    pub version: u16,
    pub project: ProjectId,
    pub replica: NodeId,
    pub sequence: u64,
    pub previous: Option<ContentId>,
    pub delta: Option<DeltaReport>,
    pub logical_profile: String,
    /// The metadata count excludes the storage-floor row itself.
    pub tables: Vec<TableCount>,
}
fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| Error::Integrity("storage floor encoding failed".into()))?;
    if bytes.len() as u64 > MAX_JSON_BYTES {
        return Err(Error::Limit("storage floor JSON bytes"));
    }
    Ok(bytes)
}
fn digest(domain: &[u8], bytes: &[u8]) -> ContentId {
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(bytes);
    ContentId::from_bytes(hash.finalize().into())
}
impl Floor {
    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            return Err(Error::Integrity("unknown storage floor version".into()));
        }
        if (self.sequence == 0 && (self.previous.is_some() || self.delta.is_some()))
            || (self.sequence != 0 && (self.previous.is_none() || self.delta.is_none()))
        {
            return Err(Error::Integrity("invalid storage floor epoch".into()));
        }
        if let Some(delta) = &self.delta
            && (delta.creates.checked_add(delta.sets) != Some(delta.records)
                || delta.records > 50_000_000
                || delta.bytes < 73
                || delta.bytes > MAX_REDO_BYTES)
        {
            return Err(Error::Integrity(
                "invalid storage floor delta report".into(),
            ));
        }
        // Declared v6 inventories can be identified in retained evidence before
        // native operations are enabled. schema::require_operational is separate.
        let profile = crate::schema::Profile::from_marker(self.logical_profile.as_bytes())
            .map_err(|_| Error::Integrity("unknown storage floor logical profile".into()))?;
        if self.sequence == 0 && self.tables.is_empty() {
            if self.logical_profile != "bimv-local-draft-v1" {
                return Err(Error::Integrity(
                    "empty genesis requires the draft profile".into(),
                ));
            }
            return Ok(());
        }
        if self.tables.len() > 64
            || self
                .tables
                .iter()
                .map(|table| table.name.as_str())
                .ne(profile.tables().iter().copied())
        {
            return Err(Error::Integrity(
                "storage floor table inventory mismatch".into(),
            ));
        }
        if self
            .tables
            .iter()
            .find(|table| table.name == "metadata")
            .map(|table| table.rows)
            != Some(2)
        {
            return Err(Error::Integrity(
                "storage floor logical metadata count".into(),
            ));
        }
        Ok(())
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        encode(self)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() as u64 > MAX_JSON_BYTES {
            return Err(Error::Limit("storage floor JSON bytes"));
        }
        let value: Self = serde_json::from_slice(bytes)
            .map_err(|_| Error::Integrity("invalid storage floor JSON".into()))?;
        if value.canonical_bytes()? != bytes {
            return Err(Error::Integrity("noncanonical storage floor JSON".into()));
        }
        Ok(value)
    }
    pub fn id(&self) -> Result<ContentId> {
        Ok(digest(FLOOR_DOMAIN, &self.canonical_bytes()?))
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Witness {
    Completed { floor: Floor },
    Prepared { prior: Floor, next: Floor },
}
impl Witness {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Completed { floor } => floor.validate(),
            Self::Prepared { prior, next } => validate_transition(prior, next),
        }
    }
}
fn validate_transition(prior: &Floor, next: &Floor) -> Result<()> {
    prior.validate()?;
    next.validate()?;
    if prior.project != next.project
        || prior.replica != next.replica
        || prior.sequence.checked_add(1) != Some(next.sequence)
        || next.previous != Some(prior.id()?)
    {
        return Err(Error::Integrity("storage floor transition mismatch".into()));
    }
    Ok(())
}
#[derive(Serialize)]
struct WitnessBody<'a> {
    version: u16,
    witness: &'a Witness,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    version: u16,
    witness: Witness,
    checksum: ContentId,
}
fn witness_bytes(witness: &Witness) -> Result<Vec<u8>> {
    witness.validate()?;
    let checksum = digest(
        WITNESS_DOMAIN,
        &encode(&WitnessBody {
            version: 1,
            witness,
        })?,
    );
    encode(&Envelope {
        version: 1,
        witness: witness.clone(),
        checksum,
    })
}
fn decode_witness(bytes: &[u8]) -> Result<Witness> {
    if bytes.len() as u64 > MAX_JSON_BYTES {
        return Err(Error::Limit("storage witness bytes"));
    }
    let value: Envelope = serde_json::from_slice(bytes)
        .map_err(|_| Error::Integrity("invalid storage witness".into()))?;
    if value.version != 1 || witness_bytes(&value.witness)? != bytes {
        return Err(Error::Integrity(
            "storage witness checksum or canonical form mismatch".into(),
        ));
    }
    Ok(value.witness)
}
fn directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(Error::Integrity(
            "storage guard directory is not a real directory".into(),
        ));
    }
    Ok(())
}
fn regular(path: &Path, maximum: u64) -> Result<File> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > maximum {
        return Err(Error::Integrity(
            "storage guard file is not regular or exceeds its bound".into(),
        ));
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() || file.metadata()?.len() > maximum {
        return Err(Error::Integrity(
            "storage guard file changed type or length".into(),
        ));
    }
    Ok(file)
}
fn bounded_json(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    regular(path, MAX_JSON_BYTES)?
        .take(MAX_JSON_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_JSON_BYTES {
        return Err(Error::Limit("storage guard JSON bytes"));
    }
    Ok(bytes)
}
fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
fn same_bytes(left: &Path, right: &Path, maximum: u64) -> Result<bool> {
    let mut left = BufReader::new(regular(left, maximum)?);
    let mut right = BufReader::new(regular(right, maximum)?);
    if left.get_ref().metadata()?.len() != right.get_ref().metadata()?.len() {
        return Ok(false);
    }
    let (mut a, mut b) = ([0u8; 65536], [0u8; 65536]);
    loop {
        let count = left.read(&mut a)?;
        if count == 0 {
            return Ok(right.read(&mut b)? == 0);
        }
        right.read_exact(&mut b[..count])?;
        if a[..count] != b[..count] {
            return Ok(false);
        }
    }
}
fn immutable_file(
    directory: &Path,
    path: &Path,
    temporary: tempfile::NamedTempFile,
    maximum: u64,
) -> Result<()> {
    match temporary.persist_noclobber(path) {
        Ok(_) => {}
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            if !same_bytes(error.file.path(), path, maximum)? {
                return Err(Error::Integrity(
                    "immutable storage guard file collision".into(),
                ));
            }
        }
        Err(error) => return Err(Error::Io(error.error)),
    }
    sync_directory(directory)
}
fn immutable_bytes(directory: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    immutable_file(directory, path, temporary, MAX_JSON_BYTES)
}

#[derive(Clone, Debug)]
pub(crate) struct GuardFiles {
    root: PathBuf,
}
impl GuardFiles {
    #[cfg(test)]
    pub fn path(&self) -> &Path {
        &self.root
    }
    fn checked(&self) -> Result<()> {
        directory(&self.root)?;
        directory(&self.root.join("redo"))?;
        directory(&self.root.join("floors"))
    }
    fn floor_path(&self, id: ContentId) -> PathBuf {
        self.root.join("floors").join(format!("{id}.json"))
    }
    fn redo_path(&self, id: ContentId) -> PathBuf {
        self.root.join("redo").join(format!("{id}.delta"))
    }
    pub fn bootstrap(repository: &Path, genesis: &Floor) -> Result<Self> {
        genesis.validate()?;
        if genesis.sequence != 0 {
            return Err(Error::Integrity(
                "storage bootstrap requires genesis".into(),
            ));
        }
        directory(repository)?;
        let repository = fs::canonicalize(repository)?;
        let root = repository.join(ROOT_NAME);
        fs::create_dir(&root)?;
        fs::create_dir(root.join("redo"))?;
        fs::create_dir(root.join("floors"))?;
        let files = Self { root };
        files.publish_floor(genesis)?;
        let bytes = witness_bytes(&Witness::Completed {
            floor: genesis.clone(),
        })?;
        immutable_bytes(&files.root, &files.root.join(WITNESS_NAME), &bytes)?;
        sync_directory(&files.root)?;
        sync_directory(&repository)?;
        Ok(files)
    }
    pub fn load(repository: &Path) -> Result<(Self, Witness)> {
        directory(repository)?;
        let files = Self {
            root: fs::canonicalize(repository)?.join(ROOT_NAME),
        };
        files.checked()?;
        let witness = files.witness()?;
        Ok((files, witness))
    }
    /// Recheck the small independent witness and its immediate references.
    /// This does not scan historical floors or full prior redo contents.
    pub fn witness(&self) -> Result<Witness> {
        self.checked()?;
        let witness = decode_witness(&bounded_json(&self.root.join(WITNESS_NAME))?)?;
        match &witness {
            Witness::Completed { floor } => self.check_floor_reference(floor)?,
            Witness::Prepared { prior, next } => {
                self.check_floor_reference(prior)?;
                self.check_floor_reference(next)?;
            }
        }
        Ok(witness)
    }
    fn publish_floor(&self, floor: &Floor) -> Result<()> {
        self.checked()?;
        immutable_bytes(
            &self.root.join("floors"),
            &self.floor_path(floor.id()?),
            &floor.canonical_bytes()?,
        )
    }
    pub fn read_floor(&self, id: ContentId) -> Result<Floor> {
        self.checked()?;
        let floor = Floor::decode(&bounded_json(&self.floor_path(id))?)?;
        if floor.id()? != id {
            return Err(Error::Integrity("storage floor filename mismatch".into()));
        }
        Ok(floor)
    }
    pub fn read_redo(&self, id: ContentId) -> Result<File> {
        self.checked()?;
        regular(&self.redo_path(id), MAX_REDO_BYTES)
    }
    fn check_floor_reference(&self, floor: &Floor) -> Result<()> {
        if self.read_floor(floor.id()?)? != *floor {
            return Err(Error::Integrity("storage witness floor mismatch".into()));
        }
        if let Some(delta) = &floor.delta {
            // Full contents are verified on publication/recovery; do not scan a
            // previous bulk transaction for every subsequent small edit.
            if self.read_redo(delta.digest)?.metadata()?.len() != delta.bytes {
                return Err(Error::Integrity("storage redo length mismatch".into()));
            }
        }
        Ok(())
    }
    /// Validate and durably publish exact evidence before the native commit.
    /// Failure is potentially uncertain once witness replacement begins.
    pub fn publish_prepared(
        &self,
        prior: &Floor,
        next: &Floor,
        tape: &Path,
        report: &DeltaReport,
    ) -> Result<()> {
        validate_transition(prior, next)?;
        if next.delta.as_ref() != Some(report) {
            return Err(Error::Integrity(
                "prepared storage delta differs from next floor".into(),
            ));
        }
        match self.witness()? {
            Witness::Completed { floor } if floor == *prior => {}
            Witness::Prepared {
                prior: old_prior,
                next: old_next,
            } if old_prior == *prior && old_next == *next => {}
            _ => {
                return Err(Error::Integrity(
                    "storage witness does not match prepared base".into(),
                ));
            }
        }
        self.check_floor_reference(prior)?;
        self.publish_redo(tape, report)?;
        self.publish_floor(prior)?;
        self.publish_floor(next)?;
        self.replace_witness(&Witness::Prepared {
            prior: prior.clone(),
            next: next.clone(),
        })
    }
    pub fn publish_completed(&self, next: &Floor) -> Result<()> {
        next.validate()?;
        match self.witness()? {
            Witness::Prepared { next: prepared, .. } if prepared == *next => {}
            Witness::Completed { floor } if floor == *next => {
                return self.check_floor_reference(next);
            }
            _ => {
                return Err(Error::Integrity(
                    "storage completion differs from prepared intent".into(),
                ));
            }
        }
        self.check_floor_reference(next)?;
        self.replace_witness(&Witness::Completed {
            floor: next.clone(),
        })
    }
    fn replace_witness(&self, witness: &Witness) -> Result<()> {
        self.checked()?;
        let target = self.root.join(WITNESS_NAME);
        regular(&target, MAX_JSON_BYTES)?;
        let bytes = witness_bytes(witness)?;
        let mut temporary = tempfile::NamedTempFile::new_in(&self.root)?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        #[cfg(not(windows))]
        temporary
            .persist(&target)
            .map_err(|error| Error::Io(error.error))?;
        #[cfg(windows)]
        {
            let (file, path) = temporary.keep().map_err(|error| Error::Io(error.error))?;
            drop(file);
            if let Err(error) = atomicwrites::replace_atomic(&path, &target) {
                let _ = fs::remove_file(path);
                return Err(Error::Io(error));
            }
        }
        sync_directory(&self.root)
    }
    fn publish_redo(&self, tape: &Path, report: &DeltaReport) -> Result<()> {
        self.checked()?;
        let input = regular(tape, MAX_REDO_BYTES)?;
        if input.metadata()?.len() != report.bytes {
            return Err(Error::Integrity(
                "captured storage tape length mismatch".into(),
            ));
        }
        let directory = self.root.join("redo");
        let mut temporary = tempfile::NamedTempFile::new_in(&directory)?;
        {
            let mut copy = Tee {
                reader: BufReader::new(input),
                writer: BufWriter::new(temporary.as_file_mut()),
                bytes: 0,
            };
            let actual = storage_delta::decode(
                &mut copy,
                MutationLimits {
                    max_value_bytes: 1 << 30,
                    ..MutationLimits::default()
                },
                |_| Ok(()),
            )?;
            if actual != *report {
                return Err(Error::Integrity(
                    "captured storage tape digest or counters mismatch".into(),
                ));
            }
            copy.writer.flush()?;
        }
        temporary.as_file().sync_all()?;
        immutable_file(
            &directory,
            &self.redo_path(report.digest),
            temporary,
            MAX_REDO_BYTES,
        )
    }
}
struct Tee<R, W> {
    reader: R,
    writer: W,
    bytes: u64,
}
impl<R: Read, W: Write> Read for Tee<R, W> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let count = self.reader.read(bytes)?;
        self.bytes = self
            .bytes
            .checked_add(count as u64)
            .filter(|total| *total <= MAX_REDO_BYTES)
            .ok_or_else(|| io::Error::other("storage redo exceeds bound"))?;
        self.writer.write_all(&bytes[..count])?;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage_delta::{Encoder, KeyEncoding};
    fn genesis() -> Floor {
        Floor {
            version: 1,
            project: ProjectId::from_bytes([1; 16]),
            replica: NodeId::from_bytes([2; 16]),
            sequence: 0,
            previous: None,
            delta: None,
            logical_profile: "bimv-local-draft-v1".into(),
            tables: vec![
                TableCount {
                    name: "branches".into(),
                    rows: 1,
                },
                TableCount {
                    name: "metadata".into(),
                    rows: 2,
                },
                TableCount {
                    name: "objects".into(),
                    rows: 0,
                },
                TableCount {
                    name: "transactions".into(),
                    rows: 0,
                },
            ],
        }
    }
    fn fixture() -> (tempfile::TempDir, GuardFiles, Floor) {
        let dir = tempfile::tempdir().unwrap();
        let floor = genesis();
        let files = GuardFiles::bootstrap(dir.path(), &floor).unwrap();
        (dir, files, floor)
    }
    fn tape(dir: &Path, key: &[u8]) -> (tempfile::NamedTempFile, DeltaReport) {
        let mut file = tempfile::NamedTempFile::new_in(dir).unwrap();
        let mut encoder = Encoder::new(file.as_file_mut(), MutationLimits::default()).unwrap();
        encoder
            .append_set(
                "branches",
                storage_delta::KeyEncoding::Utf8,
                key,
                Some(b""),
                Some(&[3; 32]),
            )
            .unwrap();
        let (_, report) = encoder.finish().unwrap();
        file.as_file().sync_all().unwrap();
        (file, report)
    }
    fn next(prior: &Floor, report: &DeltaReport) -> Floor {
        Floor {
            sequence: prior.sequence + 1,
            previous: Some(prior.id().unwrap()),
            delta: Some(report.clone()),
            ..prior.clone()
        }
    }
    #[test]
    fn canonical_floor_vector_and_empty_draft_initialization_epoch() {
        let floor = genesis();
        let bytes = floor.canonical_bytes().unwrap();
        assert_eq!(bytes.len(), 315);
        assert_eq!(
            floor.id().unwrap().to_string(),
            "79382af61c050bb6d10d8e0f271ef9ea43b9e2fe62ac21de701b88f53b9690e6"
        );
        assert_eq!(Floor::decode(&bytes).unwrap(), floor);
        let mut whitespace = bytes.clone();
        whitespace.push(b' ');
        assert!(Floor::decode(&whitespace).is_err());
        let mut empty = floor.clone();
        empty.tables.clear();
        empty.validate().unwrap();
        let dir = tempfile::tempdir().unwrap();
        GuardFiles::bootstrap(dir.path(), &empty).unwrap();
        let (_, report) = tape(dir.path(), b"main");
        let mut initialized = next(&empty, &report);
        assert!(initialized.validate().is_err());
        initialized.tables = floor.tables.clone();
        initialized.validate().unwrap();
        empty.logical_profile = "bimv-authority-journal-v2".into();
        assert!(empty.validate().is_err());
    }
    #[test]
    fn prepare_complete_and_retained_floor_chain_round_trip_without_source_mutation() {
        let (dir, files, prior) = fixture();
        let (file, report) = tape(dir.path(), b"main");
        let original = fs::read(file.path()).unwrap();
        let one = next(&prior, &report);
        files
            .publish_prepared(&prior, &one, file.path(), &report)
            .unwrap();
        assert_eq!(
            GuardFiles::load(dir.path()).unwrap().1,
            Witness::Prepared {
                prior: prior.clone(),
                next: one.clone()
            }
        );
        assert_eq!(files.read_floor(prior.id().unwrap()).unwrap(), prior);
        assert_eq!(files.read_floor(one.id().unwrap()).unwrap(), one);
        assert_eq!(
            storage_delta::decode(
                files.read_redo(report.digest).unwrap(),
                MutationLimits::default(),
                |_| Ok(())
            )
            .unwrap(),
            report
        );
        assert_eq!(fs::read(file.path()).unwrap(), original);
        files
            .publish_prepared(&prior, &one, file.path(), &report)
            .unwrap();
        files.publish_completed(&one).unwrap();
        files.publish_completed(&one).unwrap();
        let (second_file, second_report) = tape(dir.path(), b"second");
        let two = next(&one, &second_report);
        files
            .publish_prepared(&one, &two, second_file.path(), &second_report)
            .unwrap();
        files.publish_completed(&two).unwrap();
        assert_eq!(
            GuardFiles::load(dir.path()).unwrap().1,
            Witness::Completed { floor: two.clone() }
        );
        assert_eq!(files.read_floor(two.previous.unwrap()).unwrap(), one);
        assert_eq!(
            fs::read_dir(files.path().join("floors")).unwrap().count(),
            3
        );
        assert_eq!(fs::read_dir(files.path().join("redo")).unwrap().count(), 2);
    }
    #[test]
    fn invalid_transition_and_wrong_completion_never_replace_witness() {
        let (dir, files, prior) = fixture();
        let (file, report) = tape(dir.path(), b"main");
        let one = next(&prior, &report);
        let original = fs::read(files.path().join(WITNESS_NAME)).unwrap();
        for mode in 0..5 {
            let mut bad = one.clone();
            match mode {
                0 => bad.project = ProjectId::from_bytes([9; 16]),
                1 => bad.replica = NodeId::from_bytes([9; 16]),
                2 => bad.sequence = 2,
                3 => bad.previous = Some(ContentId::hash(b"wrong")),
                _ => bad.tables.swap(0, 1),
            }
            assert!(
                files
                    .publish_prepared(&prior, &bad, file.path(), &report)
                    .is_err()
            );
            assert_eq!(fs::read(files.path().join(WITNESS_NAME)).unwrap(), original);
        }
        assert!(files.publish_completed(&one).is_err());
        files
            .publish_prepared(&prior, &one, file.path(), &report)
            .unwrap();
        let pending = fs::read(files.path().join(WITNESS_NAME)).unwrap();
        let mut wrong = one.clone();
        wrong.tables[0].rows += 1;
        assert!(files.publish_completed(&wrong).is_err());
        assert_eq!(fs::read(files.path().join(WITNESS_NAME)).unwrap(), pending);
    }
    #[test]
    fn corrupt_or_mismatched_tape_is_rejected_before_prepared_publication() {
        let (dir, files, prior) = fixture();
        let (file, report) = tape(dir.path(), b"main");
        let original = fs::read(file.path()).unwrap();
        let witness = fs::read(files.path().join(WITNESS_NAME)).unwrap();
        for mode in 0..3 {
            let mut bytes = original.clone();
            let mut reported = report.clone();
            match mode {
                0 => bytes[20] ^= 1,
                1 => {
                    bytes.pop();
                }
                _ => reported.digest = ContentId::hash(b"different"),
            }
            fs::write(file.path(), bytes).unwrap();
            let one = next(&prior, &reported);
            assert!(
                files
                    .publish_prepared(&prior, &one, file.path(), &reported)
                    .is_err()
            );
            assert_eq!(fs::read(files.path().join(WITNESS_NAME)).unwrap(), witness);
            assert_eq!(fs::read_dir(files.path().join("redo")).unwrap().count(), 0);
        }
    }
    #[test]
    fn missing_or_malformed_files_never_trigger_implicit_initialization() {
        let (dir, files, prior) = fixture();
        let witness_path = files.path().join(WITNESS_NAME);
        let witness = fs::read(&witness_path).unwrap();
        for bytes in [
            &b""[..],
            &witness[..witness.len() - 1],
            &vec![b'x'; MAX_JSON_BYTES as usize + 1][..],
        ] {
            fs::write(&witness_path, bytes).unwrap();
            assert!(GuardFiles::load(dir.path()).is_err());
            assert_eq!(fs::read(&witness_path).unwrap(), bytes);
        }
        fs::write(&witness_path, &witness).unwrap();
        fs::remove_file(files.floor_path(prior.id().unwrap())).unwrap();
        assert!(GuardFiles::load(dir.path()).is_err());
        assert!(GuardFiles::bootstrap(dir.path(), &prior).is_err());
        let blank = tempfile::tempdir().unwrap();
        assert!(GuardFiles::load(blank.path()).is_err());
        assert_eq!(fs::read_dir(blank.path()).unwrap().count(), 0);
    }
    #[test]
    fn completed_witness_requires_latest_redo_presence_and_exact_length() {
        let (dir, files, prior) = fixture();
        let (file, report) = tape(dir.path(), b"main");
        let one = next(&prior, &report);
        files
            .publish_prepared(&prior, &one, file.path(), &report)
            .unwrap();
        files.publish_completed(&one).unwrap();
        let path = files.redo_path(report.digest);
        let bytes = fs::read(&path).unwrap();
        fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
        assert!(GuardFiles::load(dir.path()).is_err());
        fs::write(&path, &bytes).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(GuardFiles::load(dir.path()).is_err());
    }
    #[test]
    fn immutable_collision_is_not_overwritten_and_wrong_floor_filename_fails() {
        let (dir, files, prior) = fixture();
        let (file, report) = tape(dir.path(), b"main");
        let one = next(&prior, &report);
        let path = files.redo_path(report.digest);
        fs::write(&path, b"not the same stream").unwrap();
        assert!(
            files
                .publish_prepared(&prior, &one, file.path(), &report)
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), b"not the same stream");
        let wrong = ContentId::hash(b"different floor path");
        fs::write(files.floor_path(wrong), prior.canonical_bytes().unwrap()).unwrap();
        assert!(files.read_floor(wrong).is_err());
    }
    #[test]
    fn redo_content_is_checked_on_use_without_a_bulk_scan_on_each_health_check() {
        let (dir, files, prior) = fixture();
        let (file, report) = tape(dir.path(), b"main");
        let one = next(&prior, &report);
        files
            .publish_prepared(&prior, &one, file.path(), &report)
            .unwrap();
        files.publish_completed(&one).unwrap();
        let path = files.redo_path(report.digest);
        let mut bytes = fs::read(&path).unwrap();
        bytes[20] ^= 1;
        fs::write(&path, bytes).unwrap();
        // Matching-size evidence is referenced cheaply; recovery must decode it.
        assert!(GuardFiles::load(dir.path()).is_ok());
        assert!(
            storage_delta::decode(
                files.read_redo(report.digest).unwrap(),
                MutationLimits::default(),
                |_| Ok(())
            )
            .is_err()
        );
    }
    #[cfg(unix)]
    #[test]
    fn symlinked_guard_components_and_files_are_rejected() {
        use std::os::unix::fs::symlink;
        for component in [ROOT_NAME, "redo", "floors", WITNESS_NAME] {
            let (dir, files, _prior) = fixture();
            let path = if component == ROOT_NAME {
                dir.path().join(ROOT_NAME)
            } else {
                files.path().join(component)
            };
            let saved = dir.path().join("saved");
            fs::rename(&path, &saved).unwrap();
            symlink(&saved, &path).unwrap();
            assert!(
                GuardFiles::load(dir.path()).is_err(),
                "component {component}"
            );
        }
        let (dir, files, prior) = fixture();
        let saved = dir.path().join("floor");
        let path = files.floor_path(prior.id().unwrap());
        fs::rename(&path, &saved).unwrap();
        symlink(saved, path).unwrap();
        assert!(GuardFiles::load(dir.path()).is_err());
        let root = tempfile::tempdir().unwrap();
        let alias = root.path().join("alias");
        symlink(dir.path(), &alias).unwrap();
        assert!(GuardFiles::load(&alias).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn late_witness_publication_failure_keeps_prior_and_recovery_evidence() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, files, prior) = fixture();
        let (file, report) = tape(dir.path(), b"main");
        let one = next(&prior, &report);
        let original = fs::read(files.path().join(WITNESS_NAME)).unwrap();
        let mode = fs::metadata(files.path()).unwrap().permissions();
        fs::set_permissions(files.path(), fs::Permissions::from_mode(0o500)).unwrap();
        let result = files.publish_prepared(&prior, &one, file.path(), &report);
        fs::set_permissions(files.path(), mode).unwrap();
        assert!(result.is_err());
        assert_eq!(fs::read(files.path().join(WITNESS_NAME)).unwrap(), original);
        assert_eq!(files.read_floor(one.id().unwrap()).unwrap(), one);
        assert!(files.read_redo(report.digest).is_ok());
        assert_eq!(
            GuardFiles::load(dir.path()).unwrap().1,
            Witness::Completed { floor: prior }
        );
    }
    #[test]
    fn floor_profile_counts_and_delta_counters_are_strict() {
        let (_, _, base) = fixture();
        for mode in 0..5 {
            let mut bad = base.clone();
            match mode {
                0 => bad.version = 2,
                1 => bad.tables[1].rows = 3,
                2 => bad.tables.push(TableCount {
                    name: "future".into(),
                    rows: 0,
                }),
                3 => bad.logical_profile = "future-profile".into(),
                _ => bad.previous = Some(ContentId::hash(b"invalid genesis")),
            }
            assert!(bad.validate().is_err());
        }
        let mut encoder = Encoder::new(Vec::new(), MutationLimits::default()).unwrap();
        encoder
            .append_create("objects", KeyEncoding::Binary)
            .unwrap();
        let (_, mut report) = encoder.finish().unwrap();
        report.sets = 1;
        assert!(next(&base, &report).validate().is_err());
    }

    #[test]
    fn staged_reference_floor_requires_exact_new_inventory_and_no_empty_genesis() {
        for base in [
            crate::schema::Profile::Draft,
            crate::schema::Profile::Journal,
            crate::schema::Profile::Realization,
            crate::schema::Profile::CredentialLifecycle,
        ] {
            let profile = base.with_dag().with_ref_events().unwrap();
            let mut floor = genesis();
            floor.logical_profile = std::str::from_utf8(profile.marker()).unwrap().into();
            floor.tables = profile
                .tables()
                .iter()
                .map(|name| TableCount {
                    name: (*name).into(),
                    rows: if *name == "metadata" { 2 } else { 0 },
                })
                .collect();
            floor.validate().unwrap();
            assert_eq!(
                Floor::decode(&floor.canonical_bytes().unwrap()).unwrap(),
                floor
            );
            let mut missing = floor.clone();
            missing
                .tables
                .retain(|table| table.name != crate::schema::REF_EVENTS_NAME);
            assert!(missing.validate().is_err());
            let mut downgrade = floor.clone();
            downgrade.logical_profile = std::str::from_utf8(base.with_dag().marker())
                .unwrap()
                .into();
            assert!(downgrade.validate().is_err());
            let mut wrong_order = floor.clone();
            wrong_order.tables.swap(0, 1);
            assert!(wrong_order.validate().is_err());
            floor.tables.clear();
            assert!(
                floor.validate().is_err(),
                "v6 is never an implicit empty genesis"
            );
        }
    }
}
