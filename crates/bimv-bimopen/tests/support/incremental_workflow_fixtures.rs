// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Clean saved native inputs and retained divergent-history fixtures.
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey,
    repository::{ImportRequest, import_snapshot},
    workflow::StartIntegration,
};
use bimv_core::{ContentId, ProjectId, Repository, TransactionId};
use std::{fs, path::PathBuf};

pub const WORKSPACE: &str = "integration/incremental";
pub const HIGH: u64 = u64::MAX - 4;
pub fn tx(number: u128) -> TransactionId {
    TransactionId::from_bytes(number.to_be_bytes())
}
pub fn element(id: u64, marker: u8) -> Vec<u8> {
    assert!(marker < 128);
    let mut bytes = vec![1, 0x84, 0xa2, b'i', b'd', 0xcf];
    bytes.extend(id.to_be_bytes());
    bytes.extend([
        0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W', b'a', b'l', b'l', 0xa1, b'x',
        marker,
    ]);
    bytes.extend([0xa1, b'u', 0xc4, 3, 0, 255, 0xc1]);
    bytes
}
pub fn base() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), vec![0x81, 0xa1, b'x', 1]),
            (
                RecordKey::Meta("unknown-extension".into()),
                vec![0, 255, 0xc1],
            ),
            (RecordKey::Element(7), element(7, 0)),
            (RecordKey::Type(HIGH), element(HIGH, 0)),
            (RecordKey::View(9), element(9, 0)),
            (RecordKey::Blob(vec![255, 0, 128]), vec![0xc1, 255, 0]),
            (RecordKey::Family(8), Vec::new()),
        ]
        .into(),
    }
}
pub fn mixed() -> (NativeSnapshot, NativeSnapshot, NativeSnapshot) {
    let base = base();
    let mut ours = base.clone();
    let mut theirs = base.clone();
    ours.records.insert(RecordKey::Element(7), element(7, 1));
    theirs.records.insert(RecordKey::Element(7), element(7, 2));
    let moved = ours.records.remove(&RecordKey::Type(HIGH)).unwrap();
    ours.records.insert(RecordKey::View(HIGH), moved);
    theirs
        .records
        .insert(RecordKey::Type(HIGH), element(HIGH, 2));
    for side in [&mut ours, &mut theirs] {
        side.records
            .insert(RecordKey::Element(101), element(101, 3));
    }
    ours.records
        .insert(RecordKey::Meta("unknown-extension".into()), Vec::new());
    theirs
        .records
        .insert(RecordKey::Blob(vec![255, 0, 128]), Vec::new());
    ours.records.insert(RecordKey::Family(8), vec![0xc1]);
    theirs.records.insert(RecordKey::Family(8), vec![255]);
    theirs.records.remove(&RecordKey::View(9));
    (base, ours, theirs)
}
pub fn import(
    repo: &mut Repository,
    snapshot: &NativeSnapshot,
    branch: &str,
    number: u128,
    head: Option<ContentId>,
) -> ContentId {
    import_snapshot(
        repo,
        snapshot,
        &ImportRequest {
            branch: branch.into(),
            transaction: tx(number),
            expected_head: head,
            message: format!("Incremental workflow source {number}"),
        },
        AdapterLimits::default(),
    )
    .unwrap()
    .revision
    .expect("retained or unchanged native revision")
}
pub struct Fixture {
    // Close the database before temporary-directory cleanup, including on Windows.
    pub repository: Repository,
    pub path: PathBuf,
    pub start: StartIntegration,
    pub base: NativeSnapshot,
    pub ours: NativeSnapshot,
    pub theirs: NativeSnapshot,
    pub directory: tempfile::TempDir,
}
impl Fixture {
    pub fn new(base: NativeSnapshot, ours: NativeSnapshot, theirs: NativeSnapshot) -> Self {
        let mut builder = tempfile::Builder::new();
        builder.prefix("incremental-workflow-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir().unwrap();
        let path = directory.path().join("repository");
        let mut repository = Repository::create(&path, ProjectId::from_bytes([94; 16])).unwrap();
        let base_id = import(&mut repository, &base, "main", 1, None);
        repository
            .create_branch("alternate", Some(base_id))
            .unwrap();
        let ours_id = import(&mut repository, &ours, "main", 2, Some(base_id));
        let theirs_id = import(&mut repository, &theirs, "alternate", 3, Some(base_id));
        let start = StartIntegration {
            workspace: WORKSPACE.into(),
            target: "main".into(),
            base: base_id,
            ours: ours_id,
            theirs: theirs_id,
            expected_target_head: ours_id,
            transaction: tx(10),
        };
        Self {
            repository,
            path,
            start,
            base,
            ours,
            theirs,
            directory,
        }
    }
    pub fn mixed() -> Self {
        let (base, ours, theirs) = mixed();
        Self::new(base, ours, theirs)
    }
    pub fn witness(&self) -> ContentId {
        ContentId::hash(&fs::read(self.path.join(".bimv-storage/witness.json")).unwrap())
    }
}
