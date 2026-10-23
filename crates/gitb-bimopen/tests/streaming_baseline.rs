// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Complete streaming baseline acceptance, accounting and no-write regressions.
#![cfg(all(feature = "native", not(target_family = "wasm")))]

use gitb_bimopen::{
    AdapterLimits, Error, NativeSnapshot, RecordKey,
    repository::{
        load_snapshot,
        session::{BaselineSummary, NativeEditSession, SessionLimits},
    },
};
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, Limits, ProjectId, Repository, TransactionId,
};
use std::collections::BTreeMap;

const PROJECT: ProjectId = ProjectId::from_bytes([83; 16]);
const HIGH: u64 = u64::MAX - 16;
fn element(id: u64, marker: u8) -> Vec<u8> {
    let mut bytes = vec![1, 0x83, 0xa2, b'i', b'd', 0xcf];
    bytes.extend(id.to_be_bytes());
    bytes.extend([
        0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't', 0xa4, b'W', b'a', b'l', b'l', 0xa1, b'x',
        marker,
    ]);
    bytes
}
fn valid_snapshot() -> NativeSnapshot {
    NativeSnapshot {
        records: [
            (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
            (
                RecordKey::Meta("version".into()),
                2u32.to_le_bytes().to_vec(),
            ),
            (RecordKey::Meta("header".into()), vec![0x81, 0xa1, b'x', 1]),
            (RecordKey::Meta("journal_header".into()), vec![0x80]),
            (RecordKey::Meta("unknown".into()), vec![0, 255, 0xc1]),
            (RecordKey::Element(HIGH), element(HIGH, 1)),
            (RecordKey::Type(3), element(3, 2)),
            (RecordKey::View(4), element(4, 3)),
            (RecordKey::Journal(HIGH), Vec::new()),
            (RecordKey::Blob(vec![255, 0, 128]), vec![0, 255, 0]),
            (RecordKey::Family(7), vec![0xc1, 255]),
        ]
        .into(),
    }
}
fn native_key(key: &RecordKey) -> Vec<u8> {
    let (tag, raw) = match key {
        RecordKey::Meta(value) => (0, value.as_bytes().to_vec()),
        RecordKey::Element(id) => (1, id.to_be_bytes().to_vec()),
        RecordKey::Type(id) => (2, id.to_be_bytes().to_vec()),
        RecordKey::View(id) => (3, id.to_be_bytes().to_vec()),
        RecordKey::Blob(value) => (4, value.clone()),
        RecordKey::Family(id) => (5, id.to_be_bytes().to_vec()),
        RecordKey::Journal(id) => (6, id.to_be_bytes().to_vec()),
    };
    let mut bytes = vec![tag];
    bytes.extend(raw);
    bytes
}
fn short_hash(bytes: &[u8]) -> ElementId {
    let hash = ContentId::hash(bytes);
    ElementId::from_bytes(hash.as_bytes()[..16].try_into().unwrap())
}
fn manifest_id() -> ElementId {
    short_hash(b"gitb/bimopen-manifest-id/v1\0")
}
fn projected_id(key: &[u8]) -> ElementId {
    let mut bytes = b"gitb/bimopen-record-id/v1\0".to_vec();
    bytes.extend(key);
    short_hash(&bytes)
}
fn projected_raw(key: &[u8], value: &[u8]) -> (ElementId, Vec<u8>) {
    let mut bytes = b"gbbr\x01".to_vec();
    bytes.extend(u32::try_from(key.len()).unwrap().to_be_bytes());
    bytes.extend(key);
    bytes.extend(value);
    (projected_id(key), bytes)
}
fn rows(snapshot: &NativeSnapshot) -> BTreeMap<ElementId, Vec<u8>> {
    let mut rows: BTreeMap<_, _> = snapshot
        .records
        .iter()
        .map(|(key, value)| projected_raw(&native_key(key), value))
        .collect();
    let mut manifest =
        b"gitb/bimopen-native-records/v1\0native=2\0identity=local-u64-v1\0".to_vec();
    manifest.extend(PROJECT.as_bytes());
    assert!(rows.insert(manifest_id(), manifest).is_none());
    rows
}
struct Fixture {
    directory: tempfile::TempDir,
    repo: Repository,
    revision: ContentId,
}
impl Fixture {
    fn from_rows(rows: BTreeMap<ElementId, Vec<u8>>) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let repo = Repository::create(directory.path().join("repo"), PROJECT).unwrap();
        let revision = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([1; 16]),
                expected_head: None,
                changes: rows
                    .into_iter()
                    .map(|(element, value)| Change {
                        element,
                        expected: None,
                        value: Some(value),
                    })
                    .collect(),
                message: "Independent projected baseline fixture".into(),
            })
            .unwrap()
            .revision;
        Self {
            directory,
            repo,
            revision,
        }
    }
    fn new(snapshot: &NativeSnapshot) -> Self {
        Self::from_rows(rows(snapshot))
    }
    fn witness(&self) -> Vec<u8> {
        std::fs::read(
            self.directory
                .path()
                .join("repo/.gitb-storage/witness.json"),
        )
        .unwrap()
    }
}
fn open_summary(fixture: &mut Fixture, limits: AdapterLimits) -> Result<BaselineSummary, Error> {
    let session = NativeEditSession::open(
        &mut fixture.repo,
        "main".into(),
        fixture.revision,
        SessionLimits {
            adapter: limits,
            ..SessionLimits::default()
        },
    )?;
    Ok(session.baseline())
}
fn expected_totals(snapshot: &NativeSnapshot) -> (usize, usize, usize, usize) {
    (
        snapshot.records.len(),
        snapshot
            .records
            .iter()
            .map(|(key, value)| native_key(key).len() - 1 + value.len())
            .sum(),
        snapshot
            .records
            .keys()
            .map(|key| native_key(key).len() - 1)
            .max()
            .unwrap_or(0),
        snapshot.records.values().map(Vec::len).max().unwrap_or(0),
    )
}
fn assert_valid(snapshot: &NativeSnapshot, limits: AdapterLimits) {
    snapshot.validate(limits).unwrap();
    let mut fixture = Fixture::new(snapshot);
    let before = fixture.witness();
    let summary = open_summary(&mut fixture, limits).unwrap();
    let expected = expected_totals(snapshot);
    assert_eq!(
        (
            summary.records,
            summary.bytes,
            summary.max_key_bytes_upper_bound,
            summary.max_record_bytes_upper_bound
        ),
        expected
    );
    assert_eq!(summary.project, PROJECT);
    assert_eq!(summary.revision, fixture.revision);
    assert_eq!(
        load_snapshot(&fixture.repo, fixture.revision, limits).unwrap(),
        *snapshot
    );
    assert_eq!(fixture.repo.head("main").unwrap(), Some(fixture.revision));
    assert_eq!(fixture.witness(), before);
}
fn assert_invalid_snapshot(snapshot: &NativeSnapshot) {
    assert!(snapshot.validate(AdapterLimits::default()).is_err());
    let mut fixture = Fixture::new(snapshot);
    let before = fixture.witness();
    assert!(load_snapshot(&fixture.repo, fixture.revision, AdapterLimits::default()).is_err());
    assert!(open_summary(&mut fixture, AdapterLimits::default()).is_err());
    assert_eq!(fixture.repo.head("main").unwrap(), Some(fixture.revision));
    assert_eq!(fixture.witness(), before);
}

#[test]
fn complete_all_namespace_summary_matches_full_load_without_model_writes() {
    assert_valid(&valid_snapshot(), AdapterLimits::default());
    let mut snapshot = valid_snapshot();
    snapshot
        .records
        .insert(RecordKey::Journal(HIGH), element(HIGH, 5));
    snapshot
        .records
        .insert(RecordKey::Blob(Vec::new()), Vec::new());
    snapshot
        .records
        .insert(RecordKey::Meta("".into()), Vec::new());
    assert_valid(&snapshot, AdapterLimits::default());
}

#[test]
fn deterministic_mixed_namespaces_have_exact_summary_and_full_snapshot_equivalence() {
    let mut seed = 0x573c_91f2_08ab_6d45u64;
    for round in 0..12u8 {
        let mut snapshot = valid_snapshot();
        for index in 20..44u64 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let key = match seed % 3 {
                0 => RecordKey::Element(index),
                1 => RecordKey::Type(index),
                _ => RecordKey::View(index),
            };
            snapshot
                .records
                .insert(key, element(index, (seed & 127) as u8));
            if index % 3 == 0 {
                snapshot.records.insert(
                    RecordKey::Journal(index),
                    if seed & 1 == 0 {
                        Vec::new()
                    } else {
                        element(index, round)
                    },
                );
            }
            snapshot.records.insert(
                RecordKey::Blob(vec![255, 0, round, index as u8]),
                vec![round, index as u8, 0, 255],
            );
            snapshot
                .records
                .insert(RecordKey::Family(index), vec![0xc1, 255, round]);
        }
        snapshot
            .records
            .insert(RecordKey::Blob(vec![127, 0, round]), vec![round; 32768]);
        assert_valid(
            &snapshot,
            AdapterLimits {
                max_records: 128,
                max_record_bytes: 32768,
                max_total_bytes: 65536,
                max_key_bytes: 32,
                ..AdapterLimits::default()
            },
        );
    }
}

#[test]
fn exact_count_key_value_and_raw_total_caps_match_full_validation() {
    let snapshot = valid_snapshot();
    let (records, bytes, key, value) = expected_totals(&snapshot);
    let exact = AdapterLimits {
        max_records: records,
        max_total_bytes: bytes,
        max_key_bytes: key,
        max_record_bytes: value,
        ..AdapterLimits::default()
    };
    assert_valid(&snapshot, exact);
    for limits in [
        AdapterLimits {
            max_records: records - 1,
            ..exact
        },
        AdapterLimits {
            max_total_bytes: bytes - 1,
            ..exact
        },
        AdapterLimits {
            max_key_bytes: key - 1,
            ..exact
        },
        AdapterLimits {
            max_record_bytes: value - 1,
            ..exact
        },
    ] {
        assert!(snapshot.validate(limits).is_err());
        let mut fixture = Fixture::new(&snapshot);
        let before = fixture.witness();
        assert!(load_snapshot(&fixture.repo, fixture.revision, limits).is_err());
        assert!(open_summary(&mut fixture, limits).is_err());
        assert_eq!(fixture.witness(), before);
    }
}

#[test]
fn mandatory_metadata_and_maps_have_identical_acceptance_rules() {
    for name in ["format", "version", "header"] {
        let mut snapshot = valid_snapshot();
        snapshot.records.remove(&RecordKey::Meta(name.into()));
        assert_invalid_snapshot(&snapshot);
    }
    for (name, value) in [
        ("format", b"unsupported".to_vec()),
        ("version", vec![2, 0, 0]),
        ("header", vec![0xc0]),
        ("journal_header", vec![0xc0]),
    ] {
        let mut snapshot = valid_snapshot();
        snapshot.records.insert(RecordKey::Meta(name.into()), value);
        assert_invalid_snapshot(&snapshot);
    }
    let mut snapshot = valid_snapshot();
    snapshot
        .records
        .remove(&RecordKey::Meta("journal_header".into()));
    assert_valid(&snapshot, AdapterLimits::default());
}

#[test]
fn an_isolated_future_version_is_not_accepted_as_a_valid_baseline() {
    let mut snapshot = valid_snapshot();
    snapshot.records.insert(
        RecordKey::Meta("version".into()),
        3u32.to_le_bytes().to_vec(),
    );
    assert!(matches!(
        snapshot.validate(AdapterLimits::default()),
        Err(Error::UnsupportedVersion(3))
    ));
    let mut fixture = Fixture::new(&snapshot);
    assert!(matches!(
        load_snapshot(&fixture.repo, fixture.revision, AdapterLimits::default()),
        Err(Error::UnsupportedVersion(3))
    ));
    assert!(matches!(
        open_summary(&mut fixture, AdapterLimits::default()),
        Err(Error::UnsupportedVersion(3))
    ));
}

#[test]
fn saved_placement_ids_are_unique_but_journal_shadow_and_tombstones_are_valid() {
    for key in [RecordKey::Type(HIGH), RecordKey::View(HIGH)] {
        let mut snapshot = valid_snapshot();
        snapshot.records.insert(key, element(HIGH, 1));
        assert_invalid_snapshot(&snapshot);
    }
    let mut snapshot = valid_snapshot();
    snapshot
        .records
        .insert(RecordKey::Journal(HIGH), element(HIGH, 4));
    assert_valid(&snapshot, AdapterLimits::default());
    snapshot
        .records
        .insert(RecordKey::Journal(HIGH), Vec::new());
    assert_valid(&snapshot, AdapterLimits::default());
    snapshot
        .records
        .insert(RecordKey::Journal(HIGH), element(HIGH - 1, 4));
    assert_invalid_snapshot(&snapshot);
}

#[test]
fn malformed_saved_envelopes_are_not_hidden_by_streaming_validation() {
    for value in [
        Vec::new(),
        vec![2, 0x80],
        element(HIGH - 1, 2),
        vec![1, 0xc1],
        {
            let mut value = element(HIGH, 2);
            value.push(0);
            value
        },
    ] {
        let mut snapshot = valid_snapshot();
        snapshot.records.insert(RecordKey::Element(HIGH), value);
        assert_invalid_snapshot(&snapshot);
    }
}

fn assert_invalid_rows(rows: BTreeMap<ElementId, Vec<u8>>) {
    let mut fixture = Fixture::from_rows(rows);
    let before = fixture.witness();
    assert!(load_snapshot(&fixture.repo, fixture.revision, AdapterLimits::default()).is_err());
    assert!(open_summary(&mut fixture, AdapterLimits::default()).is_err());
    assert_eq!(fixture.repo.head("main").unwrap(), Some(fixture.revision));
    assert_eq!(fixture.witness(), before);
}
#[test]
fn foreign_truncated_noncanonical_and_misbound_projection_rows_fail_closed() {
    for (index, value) in [b"foreign record".to_vec(), b"gbbr\x01".to_vec(), {
        let mut bytes = b"gbbr\x01".to_vec();
        bytes.extend(100u32.to_be_bytes());
        bytes.push(0);
        bytes
    }]
    .into_iter()
    .enumerate()
    {
        let mut encoded = rows(&valid_snapshot());
        assert!(
            encoded
                .insert(ElementId::from_bytes([150 + index as u8; 16]), value)
                .is_none()
        );
        assert_invalid_rows(encoded);
    }
    for key in [
        Vec::new(),
        vec![7, 0, 0, 0, 0, 0, 0, 0, 0],
        vec![0, 255],
        vec![1, 0],
    ] {
        let mut encoded = rows(&valid_snapshot());
        let (id, value) = projected_raw(&key, b"opaque");
        assert!(encoded.insert(id, value).is_none());
        assert_invalid_rows(encoded);
    }
    let mut encoded = rows(&valid_snapshot());
    let (_, value) = projected_raw(&native_key(&RecordKey::Meta("new".into())), b"opaque");
    assert!(
        encoded
            .insert(
                projected_id(&native_key(&RecordKey::Meta("different".into()))),
                value
            )
            .is_none()
    );
    assert_invalid_rows(encoded);
}

#[test]
fn missing_and_changed_project_manifest_cannot_mint_streamed_baselines() {
    let mut encoded = rows(&valid_snapshot());
    assert!(encoded.remove(&manifest_id()).is_some());
    assert_invalid_rows(encoded);
    let mut encoded = rows(&valid_snapshot());
    let value = encoded.get_mut(&manifest_id()).unwrap();
    *value.last_mut().unwrap() ^= 1;
    assert_invalid_rows(encoded);
}

#[test]
fn version_diagnostic_precedes_invalid_payload_in_either_hashed_order() {
    let version = projected_id(&native_key(&RecordKey::Meta("version".into())));
    for before_version in [true, false] {
        let id = (10..8192u64)
            .find(|id| {
                (projected_id(&native_key(&RecordKey::Type(*id))) < version) == before_version
            })
            .unwrap();
        let mut snapshot = valid_snapshot();
        snapshot.records.insert(
            RecordKey::Meta("version".into()),
            3u32.to_le_bytes().to_vec(),
        );
        snapshot.records.insert(RecordKey::Type(id), vec![2, 0x80]);
        assert!(matches!(
            snapshot.validate(AdapterLimits::default()),
            Err(Error::UnsupportedVersion(3))
        ));
        let mut fixture = Fixture::new(&snapshot);
        let before = fixture.witness();
        assert!(matches!(
            load_snapshot(&fixture.repo, fixture.revision, AdapterLimits::default()),
            Err(Error::UnsupportedVersion(3))
        ));
        assert!(matches!(
            open_summary(&mut fixture, AdapterLimits::default()),
            Err(Error::UnsupportedVersion(3))
        ));
        assert_eq!(fixture.witness(), before);
    }
}

#[test]
fn arbitrary_header_fields_are_maps_rather_than_element_envelopes() {
    let mut snapshot = valid_snapshot();
    let header = vec![
        0x82, 0xa2, b'i', b'd', 0xc4, 2, 255, 0, 0xa7, b'e', b'l', b'e', b'm', b'e', b'n', b't',
        0x81, 0xa1, b'x', 1,
    ];
    snapshot
        .records
        .insert(RecordKey::Meta("header".into()), header.clone());
    snapshot
        .records
        .insert(RecordKey::Meta("journal_header".into()), header);
    assert_valid(&snapshot, AdapterLimits::default());
}

#[test]
fn an_invalid_last_payload_never_returns_a_partial_validated_summary() {
    let snapshot = valid_snapshot();
    let mut encoded = rows(&snapshot);
    let maximum = *encoded.last_key_value().unwrap().0;
    let id = (10..8192u64)
        .max_by_key(|id| projected_id(&native_key(&RecordKey::Type(*id))))
        .unwrap();
    let (identifier, value) = projected_raw(&native_key(&RecordKey::Type(id)), &element(id + 1, 1));
    assert!(
        identifier > maximum,
        "fixture invalid payload must be visited last"
    );
    assert!(encoded.insert(identifier, value).is_none());
    assert_invalid_rows(encoded);
}

#[test]
fn failed_open_does_not_change_native_state_or_broaden_core_write_limits() {
    let mut snapshot = valid_snapshot();
    snapshot
        .records
        .insert(RecordKey::Element(HIGH), element(HIGH - 1, 1));
    let mut fixture = Fixture::new(&snapshot);
    fixture
        .repo
        .set_limits(Limits {
            max_changes: 1,
            ..Limits::default()
        })
        .unwrap();
    let before = fixture.witness();
    assert!(open_summary(&mut fixture, AdapterLimits::default()).is_err());
    assert_eq!(fixture.witness(), before);
    let probe = CommitRequest {
        branch: "main".into(),
        transaction: TransactionId::from_bytes([2; 16]),
        expected_head: Some(fixture.revision),
        changes: vec![
            Change {
                element: ElementId::from_bytes([130; 16]),
                expected: None,
                value: Some(vec![1]),
            },
            Change {
                element: ElementId::from_bytes([131; 16]),
                expected: None,
                value: Some(vec![2]),
            },
        ],
        message: "Check unchanged caller write limit".into(),
    };
    assert!(matches!(
        fixture.repo.commit(&probe),
        Err(gitb_core::Error::Limit(_))
    ));
    assert_eq!(fixture.repo.head("main").unwrap(), Some(fixture.revision));
    assert_eq!(fixture.witness(), before);
}

#[test]
fn complete_validation_reads_hashes_of_payloads_outside_mandatory_metadata() {
    use redb::ReadableTable;
    let snapshot = valid_snapshot();
    let encoded = rows(&snapshot);
    let row = encoded
        .get(&projected_id(&native_key(&RecordKey::Family(7))))
        .unwrap();
    let object = Repository::blob_id(row);
    let Fixture {
        directory,
        repo,
        revision,
    } = Fixture::new(&snapshot);
    drop(repo);
    // Deliberately corrupt one immutable payload under its old identity in an
    // isolated closed fixture. Row counts and native floor bytes stay intact;
    // complete value traversal must detect the content-hash mismatch.
    let database = redb::Database::open(directory.path().join("repo/repository.redb")).unwrap();
    let transaction = database.begin_write().unwrap();
    {
        let mut objects = transaction
            .open_table(redb::TableDefinition::<&[u8], &[u8]>::new("objects"))
            .unwrap();
        let mut value = objects
            .get(object.as_bytes().as_slice())
            .unwrap()
            .unwrap()
            .value()
            .to_vec();
        *value.last_mut().unwrap() ^= 1;
        objects
            .insert(object.as_bytes().as_slice(), value.as_slice())
            .unwrap();
    }
    transaction.commit().unwrap();
    drop(database);
    let repo = Repository::open(directory.path().join("repo")).unwrap();
    let mut fixture = Fixture {
        directory,
        repo,
        revision,
    };
    let before = fixture.witness();
    assert!(matches!(
        load_snapshot(&fixture.repo, revision, AdapterLimits::default()),
        Err(Error::Core(gitb_core::Error::Integrity(_)))
    ));
    assert!(matches!(
        open_summary(&mut fixture, AdapterLimits::default()),
        Err(Error::Core(gitb_core::Error::Integrity(_)))
    ));
    assert_eq!(fixture.witness(), before);
}

#[test]
fn raw_total_quota_precedes_owned_metadata_key_decode() {
    let mut raw_key = vec![0];
    raw_key.extend([255; 128]);
    let (identifier, value) = projected_raw(&raw_key, &[]);
    let manifest = rows(&valid_snapshot()).remove(&manifest_id()).unwrap();
    // Only the manifest and hostile raw row are needed. Regardless of hashed
    // ordering, no valid native row can consume this fixture's raw allowance.
    // If key decoding happens first, the invalid UTF-8 would produce Invalid;
    // the raw quota must instead fail before key decoding/copying. The core
    // envelope allowance remains deliberately large enough to deliver the row.
    let mut fixture = Fixture::from_rows(BTreeMap::from([
        (manifest_id(), manifest),
        (identifier, value),
    ]));
    let before = fixture.witness();
    let limits = AdapterLimits {
        max_records: 100,
        max_key_bytes: 128,
        max_record_bytes: 64,
        max_total_bytes: 64,
        ..AdapterLimits::default()
    };
    assert!(matches!(
        load_snapshot(&fixture.repo, fixture.revision, limits),
        Err(Error::Limit("native total bytes"))
    ));
    assert!(matches!(
        open_summary(&mut fixture, limits),
        Err(Error::Limit("native total bytes"))
    ));
    assert_eq!(fixture.repo.head("main").unwrap(), Some(fixture.revision));
    assert_eq!(fixture.witness(), before);
}
