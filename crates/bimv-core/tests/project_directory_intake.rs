// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]

use bimv_core::{
    ContentId, Error, ProjectId, Result, TransactionId,
    adapter::{
        AdapterDeclaration, Clock, ModelAdapter, NeverCancelled, OperationContext, OperationLimits,
        opaque::{DEFAULT_CHUNK_BYTES, OpaqueAdapter},
    },
    project_directory::{
        DirectoryDeltaLimits, DirectoryDeltaObject, DirectoryEncodingLimits, DirectoryEntry,
        DirectoryPathEditLimits, DirectoryTarget, InventoryPackEndpoints, InventoryPackLimits,
        ProjectArtifact, ProjectDirectory, plan_experimental_directory_delta,
        read_experimental_inventory_pack, write_experimental_inventory_pack,
    },
    revision::{ProjectInventoryRevision, Revision, RevisionEnvelope},
};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use std::time::Duration;

// Exercise the experimental objects in a separate fixture schema.
const OBJECTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("fixture_objects");
const REFS: TableDefinition<&str, &[u8]> = TableDefinition::new("fixture_refs");
const PROJECT: ProjectId = ProjectId::from_bytes([1; 16]);
const LIMITS: DirectoryEncodingLimits = DirectoryEncodingLimits {
    max_entries: 8,
    max_name_bytes: 256,
    max_encoded_bytes: 1024,
};

struct FixedClock;
impl Clock for FixedClock {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}

fn encode(entries: &[(&str, DirectoryTarget)]) -> Vec<u8> {
    let entries = entries
        .iter()
        .map(|&(name, target)| DirectoryEntry::new(name.into(), name.into(), target).unwrap())
        .collect();
    ProjectDirectory::new(entries, LIMITS.max_entries, LIMITS.max_name_bytes)
        .unwrap()
        .encode_experimental(LIMITS)
        .unwrap()
}

fn artifact(identity: &[u8], record_root: &[u8]) -> Vec<u8> {
    let adapter = OpaqueAdapter::new(DEFAULT_CHUNK_BYTES).unwrap();
    ProjectArtifact {
        identity: ContentId::hash(identity),
        declaration: AdapterDeclaration {
            project: PROJECT,
            lineage: Vec::new(),
            descriptor: adapter.descriptor().clone(),
        },
        record_root: Some(ContentId::hash(record_root)),
    }
    .encode_experimental(
        &mut OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)
            .unwrap(),
    )
    .unwrap()
}

fn apply(db: &Database, revision: ContentId, incoming: &[&[u8]]) -> Result<()> {
    apply_staged(db, revision, |objects| {
        for &bytes in incoming {
            objects.insert(ContentId::hash(bytes).as_bytes().as_slice(), bytes)?;
        }
        Ok(())
    })
}

fn apply_staged(
    db: &Database,
    revision: ContentId,
    stage: impl FnOnce(&mut redb::Table<'_, &'static [u8], &'static [u8]>) -> Result<()>,
) -> Result<()> {
    let write = db.begin_write()?;
    {
        let mut objects = write.open_table(OBJECTS)?;
        stage(&mut objects)?;
        let load = |id: ContentId| {
            objects
                .get(id.as_bytes().as_slice())?
                .ok_or_else(|| Error::Integrity("missing fixture object".into()))
        };
        let revision_bytes = load(revision)?;
        if ContentId::hash(revision_bytes.value()) != revision {
            return Err(Error::Integrity("fixture revision ID mismatch".into()));
        }
        let envelope = ProjectInventoryRevision::decode_experimental(revision_bytes.value())?;
        let mut refs = write.open_table(REFS)?;
        let current = refs.get("main")?.ok_or(Error::HeadChanged)?;
        let [parent] = envelope.parents.as_slice() else {
            return Err(Error::Integrity(
                "fixture transition requires one parent".into(),
            ));
        };
        if current.value() != parent.as_bytes() || envelope.project != PROJECT {
            return Err(Error::HeadChanged);
        }
        drop(current);
        let parent_bytes = load(*parent)?;
        if ContentId::hash(parent_bytes.value()) != *parent {
            return Err(Error::Integrity("fixture parent ID mismatch".into()));
        }
        let parent_project = match RevisionEnvelope::decode(parent_bytes.value()) {
            Ok(legacy) => legacy.project(),
            Err(_) => ProjectInventoryRevision::decode_experimental(parent_bytes.value())?.project,
        };
        if parent_project != PROJECT {
            return Err(Error::Integrity("foreign fixture parent".into()));
        }
        let mut context =
            OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)?;
        envelope.verify_experimental_content(
            LIMITS,
            4,
            &mut context,
            |id, max_bytes| {
                let value = load(id)?;
                let bytes = value.value();
                if bytes.len() > max_bytes {
                    return Err(Error::Limit("fixture object bytes"));
                }
                Ok(bytes.to_vec())
            },
            |descriptor, _| {
                let root = descriptor.record_root.ok_or_else(|| {
                    Error::Integrity("missing fixture record root commitment".into())
                })?;
                let record = load(root)?;
                let bytes = record.value();
                if ContentId::hash(bytes) != root || !bytes.starts_with(b"fixture-record\0") {
                    return Err(Error::Integrity("invalid fixture record root".into()));
                }
                Ok(())
            },
        )?;
        refs.insert("main", revision.as_bytes().as_slice())?;
    }
    write.commit()?;
    Ok(())
}

#[test]
fn admits_only_complete_typed_fixture_closures() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let db = Database::create(file.path()).unwrap();
    let model = b"fixture-record\0model";
    let old_report = b"fixture-record\0original report";
    let new_report = b"fixture-record\0updated report";
    let model_descriptor = artifact(b"model birth", model);
    let old_descriptor = artifact(b"report birth", old_report);
    let new_descriptor = artifact(b"report birth", new_report);
    let models = encode(&[(
        "model",
        DirectoryTarget::Artifact(ContentId::hash(&model_descriptor)),
    )]);
    let models_id = ContentId::hash(&models);
    let directory_for = |report: &[u8]| {
        encode(&[
            ("Models", DirectoryTarget::Directory(models_id)),
            (
                "README.md",
                DirectoryTarget::Artifact(ContentId::hash(report)),
            ),
        ])
    };
    let legacy = RevisionEnvelope::Linear(Revision {
        project: PROJECT,
        transaction: TransactionId::from_bytes([1; 16]),
        parent: None,
        root: None,
        request: ContentId::hash(b"legacy fixture request"),
        message: "Legacy fixture".into(),
    });
    let legacy_bytes = legacy.encode().unwrap();
    let legacy_id = ContentId::hash(&legacy_bytes);
    let write = db.begin_write().unwrap();
    {
        write
            .open_table(OBJECTS)
            .unwrap()
            .insert(legacy_id.as_bytes().as_slice(), legacy_bytes.as_slice())
            .unwrap();
        write
            .open_table(REFS)
            .unwrap()
            .insert("main", legacy_id.as_bytes().as_slice())
            .unwrap();
    }
    write.commit().unwrap();

    let envelope = |parent, directory: &[u8], ordinal| {
        ProjectInventoryRevision {
            project: PROJECT,
            transaction: TransactionId::from_bytes([ordinal; 16]),
            parents: vec![parent],
            directory_root: ContentId::hash(directory),
            request: ContentId::hash(&[ordinal]),
            message: "Project inventory fixture".into(),
        }
        .encode_experimental()
        .unwrap()
    };
    let first_directory = directory_for(&old_descriptor);
    let first = envelope(legacy_id, &first_directory, 2);
    let first_id = ContentId::hash(&first);
    let first_root = ContentId::hash(&first_directory);
    let update = ProjectDirectory::replace_experimental_artifact(
        first_root,
        &["README.md"],
        ContentId::hash(&old_descriptor),
        ContentId::hash(&new_descriptor),
        DirectoryPathEditLimits {
            encoding: LIMITS,
            max_path_segments: 1,
            max_input_bytes: LIMITS.max_encoded_bytes,
            max_staged_bytes: LIMITS.max_encoded_bytes,
        },
        |id, cap| {
            assert_eq!(id, first_root);
            assert!(first_directory.len() <= cap);
            Ok(first_directory.clone())
        },
    )
    .unwrap();
    let [(next_root, next_directory)] = update.objects.as_slice() else {
        panic!("one changed directory should be staged");
    };
    assert_eq!(*next_root, update.root);
    assert_eq!(*next_directory, directory_for(&new_descriptor));
    let mut context =
        OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled).unwrap();
    let descriptor_id = ContentId::hash(&new_descriptor);
    let delta = plan_experimental_directory_delta(
        PROJECT,
        Some(first_root),
        update.root,
        DirectoryDeltaLimits {
            directory: LIMITS,
            max_depth: 2,
            max_output_objects: 2,
        },
        &mut context,
        |id, cap| {
            let bytes = if id == first_root {
                &first_directory
            } else if id == update.root {
                next_directory
            } else {
                assert_eq!(
                    id, descriptor_id,
                    "unchanged model subtree must not be loaded"
                );
                &new_descriptor
            };
            assert!(bytes.len() <= cap);
            Ok(bytes.clone())
        },
    )
    .unwrap();
    assert_eq!(delta.len(), 2);
    assert_eq!(delta[&update.root], DirectoryDeltaObject::Directory);
    assert_eq!(
        delta[&descriptor_id],
        DirectoryDeltaObject::Artifact {
            record_root: Some(ContentId::hash(new_report)),
        }
    );
    let next = envelope(first_id, next_directory, 3);
    let next_id = ContentId::hash(&next);
    let read_head = |db: &Database| {
        let read = db.begin_read().unwrap();
        let refs = read.open_table(REFS).unwrap();
        refs.get("main").unwrap().unwrap().value().to_vec()
    };

    apply(
        &db,
        first_id,
        &[
            &first,
            &first_directory,
            &models,
            &model_descriptor,
            &old_descriptor,
            model,
            old_report,
        ],
    )
    .unwrap();
    assert_eq!(read_head(&db), first_id.as_bytes());
    assert!(apply(&db, next_id, &[&next, next_directory]).is_err());
    assert!(matches!(
        apply(&db, next_id, &[&next, next_directory, &new_descriptor]),
        Err(Error::Integrity(message)) if message == "missing fixture object"
    ));
    let wrong_directory = encode(&[("Models", DirectoryTarget::Directory(ContentId::hash(model)))]);
    let wrong = envelope(first_id, &wrong_directory, 4);
    assert!(apply(&db, ContentId::hash(&wrong), &[&wrong, &wrong_directory]).is_err());
    assert_eq!(read_head(&db), first_id.as_bytes());
    {
        let read = db.begin_read().unwrap();
        let objects = read.open_table(OBJECTS).unwrap();
        assert!(
            objects
                .get(next_id.as_bytes().as_slice())
                .unwrap()
                .is_none()
        );
    }
    let mut frames = [
        (next_id, next.as_slice()),
        (update.root, next_directory.as_slice()),
        (descriptor_id, new_descriptor.as_slice()),
        (ContentId::hash(new_report), new_report.as_slice()),
    ];
    frames.sort_unstable_by_key(|frame| frame.0);
    let endpoints = InventoryPackEndpoints {
        base: first_id,
        head: next_id,
    };
    let pack_limits = InventoryPackLimits {
        max_objects: 4,
        max_object_bytes: 4096,
        max_total_bytes: 8192,
    };
    let mut pack = Vec::new();
    write_experimental_inventory_pack(&mut pack, endpoints, &frames, pack_limits).unwrap();
    let receive = |bytes: &[u8]| {
        apply_staged(&db, endpoints.head, |objects| {
            read_experimental_inventory_pack(bytes, endpoints, pack_limits, |id, frame| {
                objects.insert(id.as_bytes().as_slice(), frame)?;
                Ok(())
            })
        })
    };
    assert!(receive(&pack[..pack.len() - 1]).is_err());
    assert_eq!(read_head(&db), first_id.as_bytes());
    {
        let read = db.begin_read().unwrap();
        let objects = read.open_table(OBJECTS).unwrap();
        for (id, _) in frames {
            assert!(objects.get(id.as_bytes().as_slice()).unwrap().is_none());
        }
    }
    receive(&pack).unwrap();
    assert!(matches!(apply(&db, first_id, &[]), Err(Error::HeadChanged)));
    drop(db);

    let reopened = Database::open(file.path()).unwrap();
    assert_eq!(read_head(&reopened), next_id.as_bytes());
    let read = reopened.begin_read().unwrap();
    let objects = read.open_table(OBJECTS).unwrap();
    let retained = objects
        .get(legacy_id.as_bytes().as_slice())
        .unwrap()
        .unwrap();
    assert_eq!(retained.value(), legacy_bytes);
    assert_eq!(RevisionEnvelope::decode(retained.value()).unwrap(), legacy);
}

#[test]
fn verifies_real_repository_record_roots_for_artifacts() {
    use bimv_core::{Change, CommitRequest, ElementId, MaintenanceLimits, Repository};
    let temp = tempfile::tempdir().unwrap();
    let repo = Repository::create(temp.path().join("repo"), PROJECT).unwrap();
    let mut context =
        OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled).unwrap();
    let adapter = OpaqueAdapter::new(DEFAULT_CHUNK_BYTES).unwrap();
    let exact = AdapterDeclaration {
        project: PROJECT,
        lineage: Vec::new(),
        descriptor: adapter.descriptor().clone(),
    };
    let manifest = bimv_core::adapter::codec::encode_declaration(&exact, &mut context).unwrap();
    let receipt = repo
        .commit(&CommitRequest {
            branch: "main".into(),
            expected_head: None,
            transaction: TransactionId::from_bytes([6; 16]),
            message: "Artifact payload".into(),
            changes: vec![
                Change {
                    element: ElementId::from_bytes([1; 16]),
                    expected: None,
                    value: Some(b"retained contents".to_vec()),
                },
                Change {
                    element: bimv_core::adapter::codec::manifest_id(),
                    expected: None,
                    value: Some(manifest),
                },
            ],
        })
        .unwrap();
    let root = repo.revision(receipt.revision).unwrap().root.unwrap();
    let limits = MaintenanceLimits::default();
    let report = repo.verify_record_roots(&[root, root], limits).unwrap();
    assert_eq!(report.nodes, 2);
    assert_eq!(report.blobs, 2);
    assert_eq!(report.revisions, 0);
    let verify_inventory = |record_root: ContentId, declaration| {
        let mut context =
            OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)
                .unwrap();
        let descriptor = ProjectArtifact {
            identity: ContentId::hash(b"payload identity"),
            declaration,
            record_root: Some(record_root),
        }
        .encode_experimental(&mut context)
        .unwrap();
        let descriptor_id = ContentId::hash(&descriptor);
        let directory = encode(&[("model", DirectoryTarget::Artifact(descriptor_id))]);
        let directory_id = ContentId::hash(&directory);
        let revision = ProjectInventoryRevision {
            project: PROJECT,
            transaction: TransactionId::from_bytes([7; 16]),
            parents: vec![receipt.revision],
            directory_root: directory_id,
            request: ContentId::hash(b"inventory fixture request"),
            message: "Verify inventory payloads".into(),
        };
        repo.verify_experimental_inventory_payloads(
            &revision,
            LIMITS,
            4,
            &mut context,
            limits,
            |id, cap| {
                let bytes = if id == directory_id {
                    &directory
                } else if id == descriptor_id {
                    &descriptor
                } else {
                    return Err(Error::Integrity("missing inventory object".into()));
                };
                if bytes.len() > cap {
                    return Err(Error::Limit("fixture object bytes"));
                }
                Ok(bytes.clone())
            },
        )
    };
    assert_eq!(verify_inventory(root, exact.clone()).unwrap().blobs, 2);
    assert!(matches!(
        verify_inventory(receipt.revision, exact.clone()),
        Err(Error::Integrity(_))
    ));
    let mut different = exact;
    different
        .descriptor
        .implementation_version
        .push_str(".different");
    assert!(matches!(
        verify_inventory(root, different),
        Err(Error::Integrity(message)) if message.contains("declaration disagrees")
    ));
    assert!(matches!(
        repo.verify_record_roots(&[receipt.revision], limits),
        Err(Error::Integrity(_))
    ));
}
