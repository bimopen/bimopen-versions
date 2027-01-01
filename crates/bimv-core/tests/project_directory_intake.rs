// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
#![cfg(all(feature = "native-store", not(target_family = "wasm")))]

use bimv_core::{
    ContentId, Error, Result,
    adapter::{Clock, NeverCancelled, OperationContext, OperationLimits},
    project_directory::{
        DirectoryEncodingLimits, DirectoryEntry, DirectoryTarget, ProjectDirectory,
    },
};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use std::time::Duration;

// Exercise the experimental objects in a separate fixture schema.
const OBJECTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("fixture_objects");
const REFS: TableDefinition<&str, &[u8]> = TableDefinition::new("fixture_refs");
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

fn directory(bytes: &[u8], id: ContentId) -> Result<ProjectDirectory> {
    if ContentId::hash(bytes) != id {
        return Err(Error::Integrity("fixture directory ID mismatch".into()));
    }
    ProjectDirectory::decode_experimental(bytes, LIMITS)
}

fn apply(db: &Database, root: ContentId, incoming: &[&[u8]]) -> Result<()> {
    let write = db.begin_write()?;
    {
        let mut objects = write.open_table(OBJECTS)?;
        for &bytes in incoming {
            objects.insert(ContentId::hash(bytes).as_bytes().as_slice(), bytes)?;
        }
        let load = |id: ContentId| {
            objects
                .get(id.as_bytes().as_slice())?
                .ok_or_else(|| Error::Integrity("missing fixture object".into()))
        };
        let mut context =
            OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)?;
        directory(load(root)?.value(), root)?.visit_artifacts(
            4,
            &mut context,
            |id, _| directory(load(id)?.value(), id),
            |id, _| {
                let value = load(id)?;
                let bytes = value.value();
                if ContentId::hash(bytes) != id || !bytes.starts_with(b"fixture-artifact\0") {
                    return Err(Error::Integrity("invalid fixture artifact".into()));
                }
                Ok(())
            },
        )?;
        write
            .open_table(REFS)?
            .insert("main", root.as_bytes().as_slice())?;
    }
    write.commit()?;
    Ok(())
}

#[test]
fn admits_only_complete_typed_fixture_closures() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let db = Database::create(file.path()).unwrap();
    let model = b"fixture-artifact\0model";
    let old_report = b"fixture-artifact\0original report";
    let new_report = b"fixture-artifact\0updated report";
    let models = encode(&[("model", DirectoryTarget::Artifact(ContentId::hash(model)))]);
    let models_id = ContentId::hash(&models);
    let revision = |report: &[u8]| {
        encode(&[
            ("Models", DirectoryTarget::Directory(models_id)),
            (
                "README.md",
                DirectoryTarget::Artifact(ContentId::hash(report)),
            ),
        ])
    };
    let first = revision(old_report);
    let next = revision(new_report);
    let first_id = ContentId::hash(&first);
    let next_id = ContentId::hash(&next);
    let read_head = || {
        let read = db.begin_read().unwrap();
        let refs = read.open_table(REFS).unwrap();
        refs.get("main").unwrap().unwrap().value().to_vec()
    };

    apply(&db, first_id, &[&first, &models, model, old_report]).unwrap();
    assert_eq!(read_head(), first_id.as_bytes());
    assert!(apply(&db, next_id, &[&next]).is_err());
    let wrong = encode(&[("Models", DirectoryTarget::Directory(ContentId::hash(model)))]);
    assert!(apply(&db, ContentId::hash(&wrong), &[&wrong]).is_err());
    assert_eq!(read_head(), first_id.as_bytes());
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
    apply(&db, next_id, &[&next, new_report]).unwrap();
    assert_eq!(read_head(), next_id.as_bytes());
}
