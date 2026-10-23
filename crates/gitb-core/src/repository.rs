// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::codec::{self, Reader};
use crate::tree::{self, Objects};
use crate::{ContentId, ElementId, Error, ProjectId, Result, TransactionId};
use redb::{Database, Durability, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    path::Path,
};

pub(crate) const META: TableDefinition<&str, &[u8]> = TableDefinition::new("metadata");
pub(crate) const OBJECTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("objects");
pub(crate) const REFS: TableDefinition<&str, &[u8]> = TableDefinition::new("branches");
pub(crate) const TRANSACTIONS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("transactions");
pub(crate) const FORMAT: &[u8] = b"gitb-local-draft-v1";

/// Resource limits are checked before opening a write transaction.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_changes: usize,
    pub max_value_bytes: usize,
    pub max_commit_bytes: usize,
    pub max_message_bytes: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_changes: 10_000,
            max_value_bytes: 1 << 20,
            max_commit_bytes: 16 << 20,
            max_message_bytes: 4096,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub element: ElementId,
    /// Exact previous blob identity, or None to require absence.
    pub expected: Option<ContentId>,
    /// None deletes the element; Some(empty) stores a present empty value.
    pub value: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitRequest {
    pub branch: String,
    pub transaction: TransactionId,
    pub expected_head: Option<ContentId>,
    pub changes: Vec<Change>,
    pub message: String,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct WriteStats {
    pub objects_read: u64,
    pub objects_inserted: u64,
    pub bytes_inserted: u64,
}

/// A local draft receipt has no verified attribution or shared admission claim.
#[derive(Clone, Debug, Serialize)]
pub struct Receipt {
    pub revision: ContentId,
    pub durability: &'static str,
    pub attribution: &'static str,
    pub replayed: bool,
    pub stats: WriteStats,
}

#[derive(Clone, Debug, Serialize)]
pub struct Revision {
    pub project: ProjectId,
    pub transaction: TransactionId,
    pub parent: Option<ContentId>,
    pub root: Option<ContentId>,
    pub request: ContentId,
    pub message: String,
}
impl Revision {
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut b = codec::header(codec::REVISION);
        b.extend_from_slice(self.project.as_bytes());
        b.extend_from_slice(self.transaction.as_bytes());
        codec::put_option(&mut b, self.parent);
        codec::put_option(&mut b, self.root);
        b.extend_from_slice(self.request.as_bytes());
        codec::put_bytes(&mut b, self.message.as_bytes());
        b
    }
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader::new(bytes, codec::REVISION)?;
        let project = ProjectId::from_bytes(r.array()?);
        let transaction = TransactionId::from_bytes(r.array()?);
        let parent = r.option()?;
        let root = r.option()?;
        let request = ContentId::from_bytes(r.array()?);
        let message = std::str::from_utf8(r.bytes(4096)?)
            .map_err(|_| Error::Integrity("revision message is not UTF-8".into()))?
            .to_owned();
        r.finish()?;
        Ok(Self {
            project,
            transaction,
            parent,
            root,
            request,
            message,
        })
    }
}

struct ReadObjects<T> {
    table: T,
    stats: WriteStats,
}
impl<T: ReadableTable<&'static [u8], &'static [u8]>> Objects for ReadObjects<T> {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        self.stats.objects_read += 1;
        let guard = self
            .table
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = guard.value();
        if ContentId::hash(bytes) != id {
            return Err(Error::Integrity(format!("content hash mismatch: {id}")));
        }
        Ok(bytes.to_vec())
    }
    fn put(&mut self, _: &[u8]) -> Result<ContentId> {
        Err(Error::Invalid("read-only object view".into()))
    }
}
struct WriteObjects<'a> {
    table: redb::Table<'a, &'static [u8], &'static [u8]>,
    stats: WriteStats,
}
impl Objects for WriteObjects<'_> {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        self.stats.objects_read += 1;
        let guard = self
            .table
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        if ContentId::hash(guard.value()) != id {
            return Err(Error::Integrity(format!("content hash mismatch: {id}")));
        }
        Ok(guard.value().to_vec())
    }
    fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
        let id = ContentId::hash(bytes);
        if let Some(old) = self.table.get(id.as_bytes().as_slice())? {
            if old.value() != bytes {
                return Err(Error::Integrity(
                    "content collision or storage corruption".into(),
                ));
            }
            return Ok(id);
        }
        self.table.insert(id.as_bytes().as_slice(), bytes)?;
        self.stats.objects_inserted += 1;
        self.stats.bytes_inserted += bytes.len() as u64;
        Ok(id)
    }
}

pub struct Repository {
    pub(crate) db: Database,
    pub(crate) project: ProjectId,
    limits: Limits,
}

pub(crate) fn branch_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-/.".contains(&c))
        || name
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(Error::Invalid(
            "branch requires a portable nonempty name".into(),
        ));
    }
    Ok(())
}
pub(crate) fn read_head(bytes: &[u8]) -> Result<Option<ContentId>> {
    match bytes.len() {
        0 => Ok(None),
        32 => Ok(Some(ContentId::from_bytes(
            bytes.try_into().expect("length checked"),
        ))),
        _ => Err(Error::Integrity("invalid branch head".into())),
    }
}
pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(path)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

impl Repository {
    /// Create a new repository directory. Existing paths are never initialized or overwritten.
    pub fn create(path: impl AsRef<Path>, project: ProjectId) -> Result<Self> {
        let path = path.as_ref();
        fs::create_dir(path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path.join("repository.redb"))?;
        let db = Database::builder().create_file(file)?;
        let mut tx = db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        {
            let mut meta = tx.open_table(META)?;
            meta.insert("format", FORMAT)?;
            meta.insert("project", project.as_bytes().as_slice())?;
            tx.open_table(OBJECTS)?;
            tx.open_table(TRANSACTIONS)?;
            tx.open_table(REFS)?.insert("main", &[][..])?;
        }
        tx.commit()?;
        sync_directory(path)?;
        sync_directory(
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?;
        Ok(Self {
            db,
            project,
            limits: Limits::default(),
        })
    }
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let db = Database::open(path.as_ref().join("repository.redb"))?;
        let project;
        {
            let tx = db.begin_read()?;
            let meta = tx.open_table(META)?;
            if meta.get("format")?.as_ref().map(|v| v.value()) != Some(FORMAT) {
                return Err(Error::Integrity("unsupported repository format".into()));
            }
            let bytes = meta
                .get("project")?
                .ok_or_else(|| Error::Integrity("missing project identity".into()))?;
            project = ProjectId::from_bytes(
                bytes
                    .value()
                    .try_into()
                    .map_err(|_| Error::Integrity("invalid project identity".into()))?,
            );
        }
        Ok(Self {
            db,
            project,
            limits: Limits::default(),
        })
    }
    pub fn project(&self) -> ProjectId {
        self.project
    }
    pub fn set_limits(&mut self, limits: Limits) -> Result<()> {
        if limits.max_message_bytes > 4096 {
            return Err(Error::Invalid(
                "message limit exceeds profile maximum".into(),
            ));
        }
        self.limits = limits;
        Ok(())
    }
    pub fn head(&self, branch: &str) -> Result<Option<ContentId>> {
        branch_name(branch)?;
        let tx = self.db.begin_read()?;
        let refs = tx.open_table(REFS)?;
        let value = refs
            .get(branch)?
            .ok_or_else(|| Error::BranchMissing(branch.into()))?;
        read_head(value.value())
    }
    pub fn create_branch(&self, branch: &str, from: Option<ContentId>) -> Result<()> {
        branch_name(branch)?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        if let Some(id) = from {
            let mut store = ReadObjects {
                table: tx.open_table(OBJECTS)?,
                stats: WriteStats::default(),
            };
            let revision = Revision::decode(&store.get(id)?)?;
            if revision.project != self.project {
                return Err(Error::Integrity("foreign project revision".into()));
            }
        }
        {
            let mut refs = tx.open_table(REFS)?;
            if refs.get(branch)?.is_some() {
                return Err(Error::BranchExists(branch.into()));
            }
            refs.insert(
                branch,
                from.as_ref()
                    .map(|h| h.as_bytes().as_slice())
                    .unwrap_or(&[]),
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn revision(&self, id: ContentId) -> Result<Revision> {
        let tx = self.db.begin_read()?;
        let mut store = ReadObjects {
            table: tx.open_table(OBJECTS)?,
            stats: WriteStats::default(),
        };
        let rev = Revision::decode(&store.get(id)?)?;
        if rev.project != self.project {
            return Err(Error::Integrity("foreign project revision".into()));
        }
        Ok(rev)
    }
    pub fn value(&self, revision: ContentId, element: ElementId) -> Result<Option<Vec<u8>>> {
        let tx = self.db.begin_read()?;
        let mut store = ReadObjects {
            table: tx.open_table(OBJECTS)?,
            stats: WriteStats::default(),
        };
        let rev = Revision::decode(&store.get(revision)?)?;
        if rev.project != self.project {
            return Err(Error::Integrity("foreign project revision".into()));
        }
        let Some(id) = tree::get(&mut store, rev.root, element)? else {
            return Ok(None);
        };
        let bytes = store.get(id)?;
        Reader::new(&bytes, codec::BLOB)?;
        Ok(Some(bytes[4..].to_vec()))
    }
    pub fn blob_id(value: &[u8]) -> ContentId {
        let mut bytes = codec::header(codec::BLOB);
        bytes.extend_from_slice(value);
        ContentId::hash(&bytes)
    }
    fn fingerprint(&self, request: &CommitRequest) -> Result<ContentId> {
        branch_name(&request.branch)?;
        if request.changes.is_empty() {
            return Err(Error::Invalid("empty changeset".into()));
        }
        if request.changes.len() > self.limits.max_changes {
            return Err(Error::Limit("changes per commit"));
        }
        if request.message.len() > self.limits.max_message_bytes {
            return Err(Error::Limit("message bytes"));
        }
        let mut total = 0usize;
        let mut ids = BTreeSet::new();
        for c in &request.changes {
            if !ids.insert(c.element) {
                return Err(Error::Invalid("duplicate element in changeset".into()));
            }
            if let Some(value) = &c.value {
                if value.len() > self.limits.max_value_bytes {
                    return Err(Error::Limit("element value bytes"));
                }
                total = total
                    .checked_add(value.len())
                    .ok_or(Error::Limit("changeset bytes"))?;
            }
        }
        if total > self.limits.max_commit_bytes {
            return Err(Error::Limit("changeset bytes"));
        }
        let mut b = b"gitb/local-draft-request/v1\0".to_vec();
        b.extend_from_slice(self.project.as_bytes());
        b.extend_from_slice(request.transaction.as_bytes());
        codec::put_bytes(&mut b, request.branch.as_bytes());
        codec::put_option(&mut b, request.expected_head);
        codec::put_bytes(&mut b, request.message.as_bytes());
        let mut changes: Vec<_> = request.changes.iter().collect();
        changes.sort_unstable_by_key(|c| c.element);
        b.extend_from_slice(&(changes.len() as u64).to_be_bytes());
        for change in changes {
            b.extend_from_slice(change.element.as_bytes());
            codec::put_option(&mut b, change.expected);
            b.push(u8::from(change.value.is_some()));
            if let Some(value) = &change.value {
                codec::put_bytes(&mut b, value);
            }
        }
        Ok(ContentId::hash(&b))
    }
    /// Atomically save an unattributed local draft with idempotent retry.
    /// A transaction ID is project-scoped and cannot be reused for changed input.
    pub fn commit(&self, request: &CommitRequest) -> Result<Receipt> {
        let fingerprint = self.fingerprint(request)?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        {
            let transactions = tx.open_table(TRANSACTIONS)?;
            if let Some(old) = transactions.get(request.transaction.as_bytes().as_slice())? {
                let bytes = old.value();
                if bytes.len() != 64 {
                    return Err(Error::Integrity("invalid transaction receipt".into()));
                }
                if &bytes[..32] != fingerprint.as_bytes() {
                    return Err(Error::TransactionReused);
                }
                let id = ContentId::from_bytes(bytes[32..].try_into().expect("length checked"));
                let mut store = ReadObjects {
                    table: tx.open_table(OBJECTS)?,
                    stats: WriteStats::default(),
                };
                let revision = Revision::decode(&store.get(id)?)?;
                if revision.project != self.project
                    || revision.transaction != request.transaction
                    || revision.request != fingerprint
                    || revision.parent != request.expected_head
                    || revision.message != request.message
                {
                    return Err(Error::Integrity(
                        "retry receipt does not match its revision".into(),
                    ));
                }
                return Ok(Receipt {
                    revision: id,
                    durability: "local-durable",
                    attribution: "unattributed-draft",
                    replayed: true,
                    stats: store.stats,
                });
            }
        }
        let head = {
            let refs = tx.open_table(REFS)?;
            let value = refs
                .get(request.branch.as_str())?
                .ok_or_else(|| Error::BranchMissing(request.branch.clone()))?;
            read_head(value.value())?
        };
        if head != request.expected_head {
            return Err(Error::HeadChanged);
        }
        let (revision_id, stats) = {
            let mut store = WriteObjects {
                table: tx.open_table(OBJECTS)?,
                stats: WriteStats::default(),
            };
            let mut root = match head {
                None => None,
                Some(id) => {
                    let parent = Revision::decode(&store.get(id)?)?;
                    if parent.project != self.project {
                        return Err(Error::Integrity("foreign project revision".into()));
                    }
                    parent.root
                }
            };
            for change in &request.changes {
                if tree::get(&mut store, root, change.element)? != change.expected {
                    return Err(Error::Precondition(change.element.to_string()));
                }
            }
            let mut changes: Vec<_> = request.changes.iter().collect();
            changes.sort_unstable_by_key(|c| c.element);
            let mut initial = Vec::new();
            let empty = root.is_none();
            for change in changes {
                let value = match &change.value {
                    None => None,
                    Some(value) => {
                        let mut bytes = codec::header(codec::BLOB);
                        bytes.extend_from_slice(value);
                        Some(store.put(&bytes)?)
                    }
                };
                if empty {
                    if let Some(value) = value {
                        initial.push((change.element, value));
                    }
                } else {
                    root = tree::set(&mut store, root, change.element, value)?;
                }
            }
            if empty {
                root = tree::build(&mut store, &initial)?;
            }
            let revision = Revision {
                project: self.project,
                transaction: request.transaction,
                parent: head,
                root,
                request: fingerprint,
                message: request.message.clone(),
            };
            (store.put(&revision.encode())?, store.stats)
        };
        tx.open_table(REFS)?
            .insert(request.branch.as_str(), revision_id.as_bytes().as_slice())?;
        let mut receipt = fingerprint.as_bytes().to_vec();
        receipt.extend_from_slice(revision_id.as_bytes());
        tx.open_table(TRANSACTIONS)?.insert(
            request.transaction.as_bytes().as_slice(),
            receipt.as_slice(),
        )?;
        tx.commit()?;
        Ok(Receipt {
            revision: revision_id,
            durability: "local-durable",
            attribution: "unattributed-draft",
            replayed: false,
            stats,
        })
    }
}

#[cfg(test)]
mod crash_tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
    };

    #[test]
    fn corrupt_content_is_detected_instead_of_returning_wrong_geometry() {
        let t = tempfile::TempDir::new().unwrap();
        let r = Repository::create(t.path().join("repo"), ProjectId::from_bytes([1; 16])).unwrap();
        let element = ElementId::from_bytes([2; 16]);
        let q = CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([3; 16]),
            expected_head: None,
            changes: vec![Change {
                element,
                expected: None,
                value: Some(b"wall".to_vec()),
            }],
            message: "Draft".into(),
        };
        let receipt = r.commit(&q).unwrap();
        let tx = r.db.begin_write().unwrap();
        tx.open_table(OBJECTS)
            .unwrap()
            .insert(
                Repository::blob_id(b"wall").as_bytes().as_slice(),
                b"corrupt".as_slice(),
            )
            .unwrap();
        tx.commit().unwrap();
        assert!(matches!(
            r.value(receipt.revision, element),
            Err(Error::Integrity(_))
        ));
    }

    #[test]
    fn retry_does_not_acknowledge_a_missing_or_mismatched_revision() {
        for missing in [false, true] {
            let t = tempfile::TempDir::new().unwrap();
            let r =
                Repository::create(t.path().join("repo"), ProjectId::from_bytes([1; 16])).unwrap();
            let first = CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([1; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([1; 16]),
                    expected: None,
                    value: Some(b"first".to_vec()),
                }],
                message: "First draft".into(),
            };
            let a = r.commit(&first).unwrap();
            let b = r
                .commit(&CommitRequest {
                    branch: "main".into(),
                    transaction: TransactionId::from_bytes([2; 16]),
                    expected_head: Some(a.revision),
                    changes: vec![Change {
                        element: ElementId::from_bytes([2; 16]),
                        expected: None,
                        value: Some(b"second".to_vec()),
                    }],
                    message: "Second draft".into(),
                })
                .unwrap();
            let revision = r.revision(a.revision).unwrap();
            let mut receipt = revision.request.as_bytes().to_vec();
            receipt.extend_from_slice(if missing {
                &[99; 32]
            } else {
                b.revision.as_bytes()
            });
            let tx = r.db.begin_write().unwrap();
            tx.open_table(TRANSACTIONS)
                .unwrap()
                .insert(first.transaction.as_bytes().as_slice(), receipt.as_slice())
                .unwrap();
            tx.commit().unwrap();
            assert!(
                r.commit(&first).is_err(),
                "a corrupted retry index cannot acknowledge an unrelated revision"
            );
            assert_eq!(r.head("main").unwrap(), Some(b.revision));
        }
    }

    #[test]
    #[ignore = "subprocess worker invoked by crash recovery tests"]
    fn crash_worker() {
        let Ok(path) = std::env::var("GITB_TEST_CRASH_PATH") else {
            return;
        };
        let mode = std::env::var("GITB_TEST_CRASH_MODE").unwrap();
        let r = Repository::open(path).unwrap();
        if mode == "before" {
            let tx = r.db.begin_write().unwrap();
            tx.open_table(REFS)
                .unwrap()
                .insert("main", [9u8; 32].as_slice())
                .unwrap();
            println!("GITB_READY");
            std::io::stdout().flush().unwrap();
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
            drop(tx);
        } else {
            r.commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([3; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([2; 16]),
                    expected: None,
                    value: Some(b"wall".to_vec()),
                }],
                message: "Draft".into(),
            })
            .unwrap();
            println!("GITB_READY");
            std::io::stdout().flush().unwrap();
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
        }
    }
    fn kill_at_barrier(mode: &str) -> (tempfile::TempDir, Repository) {
        let t = tempfile::TempDir::new().unwrap();
        let path = t.path().join("repo");
        drop(Repository::create(&path, ProjectId::from_bytes([1; 16])).unwrap());
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "repository::crash_tests::crash_worker",
                "--ignored",
                "--nocapture",
            ])
            .env("GITB_TEST_CRASH_PATH", &path)
            .env("GITB_TEST_CRASH_MODE", mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let output = child.stdout.take().unwrap();
        let reader = std::thread::spawn(move || {
            let ready = BufReader::new(output)
                .lines()
                .any(|line| line.is_ok_and(|line| line.trim() == "GITB_READY"));
            let _ = sender.send(ready);
        });
        if receiver.recv_timeout(std::time::Duration::from_secs(10)) != Ok(true) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            panic!("crash worker did not reach barrier");
        }
        reader.join().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        (t, Repository::open(path).unwrap())
    }
    #[test]
    fn killed_before_commit_retains_the_previous_head() {
        let (_t, r) = kill_at_barrier("before");
        assert_eq!(r.head("main").unwrap(), None);
    }
    #[test]
    fn killed_after_durable_commit_retains_revision_and_retry_identity() {
        let (_t, r) = kill_at_barrier("after");
        let head = r.head("main").unwrap().unwrap();
        assert_eq!(
            r.value(head, ElementId::from_bytes([2; 16])).unwrap(),
            Some(b"wall".to_vec())
        );
        let retry = r
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([3; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([2; 16]),
                    expected: None,
                    value: Some(b"wall".to_vec()),
                }],
                message: "Draft".into(),
            })
            .unwrap();
        assert!(retry.replayed);
        assert_eq!(retry.revision, head);
    }
}

#[cfg(test)]
mod io_failure_tests {
    use super::*;
    use redb::{StorageBackend, backends::InMemoryBackend};
    use std::{
        io,
        sync::{
            Arc,
            atomic::{AtomicU8, AtomicUsize, Ordering},
        },
    };

    #[derive(Debug)]
    struct FailingBackend {
        inner: InMemoryBackend,
        mode: Arc<AtomicU8>,
        failures: Arc<AtomicUsize>,
    }
    impl FailingBackend {
        fn check(&self, mode: u8) -> io::Result<()> {
            if self.mode.load(Ordering::SeqCst) == mode {
                self.failures.fetch_add(1, Ordering::SeqCst);
                if mode == 1 {
                    return Err(io::Error::new(
                        io::ErrorKind::StorageFull,
                        "injected capacity failure",
                    ));
                }
                return Err(io::Error::other("injected flush failure"));
            }
            Ok(())
        }
    }
    impl StorageBackend for FailingBackend {
        fn len(&self) -> io::Result<u64> {
            self.inner.len()
        }
        fn read(&self, offset: u64, out: &mut [u8]) -> io::Result<()> {
            self.inner.read(offset, out)
        }
        fn set_len(&self, len: u64) -> io::Result<()> {
            self.check(1)?;
            self.inner.set_len(len)
        }
        fn write(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
            self.check(1)?;
            self.inner.write(offset, bytes)
        }
        fn sync_data(&self) -> io::Result<()> {
            self.check(2)?;
            self.inner.sync_data()
        }
    }
    fn fails_without_receipt(mode: u8) {
        let control = Arc::new(AtomicU8::new(0));
        let failures = Arc::new(AtomicUsize::new(0));
        let db = Database::builder()
            .create_with_backend(FailingBackend {
                inner: InMemoryBackend::new(),
                mode: control.clone(),
                failures: failures.clone(),
            })
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(OBJECTS).unwrap();
        tx.open_table(TRANSACTIONS).unwrap();
        tx.open_table(REFS)
            .unwrap()
            .insert("main", &[][..])
            .unwrap();
        tx.commit().unwrap();
        // This backend is deliberately synthetic and is never exposed by the public API.
        let repo = Repository {
            db,
            project: ProjectId::from_bytes([1; 16]),
            limits: Limits::default(),
        };
        control.store(mode, Ordering::SeqCst);
        let result = repo.commit(&CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([2; 16]),
            expected_head: None,
            changes: vec![Change {
                element: ElementId::from_bytes([3; 16]),
                expected: None,
                value: Some(b"wall".to_vec()),
            }],
            message: "Draft".into(),
        });
        control.store(0, Ordering::SeqCst);
        assert!(
            result.is_err(),
            "I/O failure must not produce a local-durable receipt"
        );
        assert!(
            failures.load(Ordering::SeqCst) > 0,
            "the intended fault was not exercised"
        );
    }
    #[test]
    fn capacity_error_is_not_a_durable_acknowledgment() {
        fails_without_receipt(1);
    }
    #[test]
    fn sync_error_is_not_a_durable_acknowledgment() {
        fails_without_receipt(2);
    }
}
