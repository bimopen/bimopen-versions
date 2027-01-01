// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{DirectoryEncodingLimits, DirectoryTarget, ProjectArtifact, ProjectDirectory};
use crate::{ContentId, Error, ProjectId, Result, adapter::OperationContext};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectoryDeltaObject {
    Directory,
    Artifact { record_root: Option<ContentId> },
}

#[derive(Clone, Copy, Debug)]
pub struct DirectoryDeltaLimits {
    pub directory: DirectoryEncodingLimits,
    pub max_depth: usize,
    pub max_output_objects: usize,
}

/// Plan candidate metadata for a head directory relative to an exact base.
/// Equal edges are skipped. The caller must independently verify the receiver
/// base and the final closure before moving a reference. Payloads are not read.
/// The loader checks its byte ceiling before copying an object.
pub fn plan_experimental_directory_delta(
    project: ProjectId,
    base: Option<ContentId>,
    head: ContentId,
    limits: DirectoryDeltaLimits,
    context: &mut OperationContext<'_>,
    mut load: impl FnMut(ContentId, usize) -> Result<Vec<u8>>,
) -> Result<BTreeMap<ContentId, DirectoryDeltaObject>> {
    context.check()?;
    let mut objects = BTreeMap::new();
    let mut pending = vec![(
        base.map(DirectoryTarget::Directory),
        DirectoryTarget::Directory(head),
        0usize,
    )];
    while let Some((before, after, depth)) = pending.pop() {
        context.charge_work(1)?;
        if before == Some(after) {
            continue;
        }
        let (id, object) = match after {
            DirectoryTarget::Directory(id) => {
                if depth > limits.max_depth {
                    return Err(Error::Limit("project directory delta depth"));
                }
                let mut read_directory = |id| {
                    let bytes =
                        checked_load(id, limits.directory.max_encoded_bytes, context, &mut load)?;
                    context.charge_input(bytes.len())?;
                    ProjectDirectory::decode_experimental(&bytes, limits.directory)
                };
                let head = read_directory(id)?;
                let base = match before {
                    Some(DirectoryTarget::Directory(id)) => Some(read_directory(id)?),
                    _ => None,
                };
                context.charge_work(head.entries().len())?;
                if let Some(base) = &base {
                    context.charge_work(base.entries().len())?;
                    for change in base.changes(&head) {
                        use super::DirectoryChange;
                        let (old, new) = match change {
                            DirectoryChange::Added(new) => (None, new),
                            DirectoryChange::Modified { before, after } => {
                                (Some(before.target()), after)
                            }
                            DirectoryChange::Removed(_) => continue,
                        };
                        schedule(&mut pending, old, new.target(), depth, context)?;
                    }
                } else {
                    for entry in head.entries() {
                        schedule(&mut pending, None, entry.target(), depth, context)?;
                    }
                }
                (id, DirectoryDeltaObject::Directory)
            }
            DirectoryTarget::Artifact(id) => {
                if matches!(
                    objects.get(&id),
                    Some(DirectoryDeltaObject::Artifact { .. })
                ) {
                    continue;
                }
                let bytes =
                    checked_load(id, context.limits().max_metadata_bytes, context, &mut load)?;
                let artifact = ProjectArtifact::decode_experimental(&bytes, project, context)?;
                (
                    id,
                    DirectoryDeltaObject::Artifact {
                        record_root: artifact.record_root,
                    },
                )
            }
        };
        if !objects.contains_key(&id) && objects.len() >= limits.max_output_objects {
            return Err(Error::Limit("project directory delta output objects"));
        }
        objects.insert(id, object);
    }
    context.check()?;
    Ok(objects)
}

fn schedule(
    pending: &mut Vec<(Option<DirectoryTarget>, DirectoryTarget, usize)>,
    before: Option<DirectoryTarget>,
    after: DirectoryTarget,
    depth: usize,
    context: &mut OperationContext<'_>,
) -> Result<()> {
    context.charge_edges(1)?;
    if before != Some(after) {
        let depth = depth
            .checked_add(1)
            .ok_or(Error::Limit("project directory delta depth"))?;
        pending
            .try_reserve(1)
            .map_err(|_| Error::Limit("project directory delta pending allocation"))?;
        pending.push((before, after, depth));
    }
    Ok(())
}

fn checked_load(
    id: ContentId,
    max_bytes: usize,
    context: &mut OperationContext<'_>,
    load: &mut impl FnMut(ContentId, usize) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    context.check()?;
    let bytes = load(id, max_bytes)?;
    if bytes.len() > max_bytes {
        return Err(Error::Limit("project directory delta object bytes"));
    }
    context.charge_work(bytes.len())?;
    if ContentId::hash(&bytes) != id {
        return Err(Error::Integrity(
            "project directory delta object ID mismatch".into(),
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        adapter::{
            AdapterDeclaration, Clock, ModelAdapter, NeverCancelled, OperationLimits,
            opaque::OpaqueAdapter,
        },
        project_directory::DirectoryEntry,
    };
    use std::time::Duration;

    struct FixedClock;
    impl Clock for FixedClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn skips_shared_edges_and_reports_only_changed_metadata() {
        let limits = DirectoryDeltaLimits {
            directory: DirectoryEncodingLimits {
                max_entries: 4,
                max_name_bytes: 64,
                max_encoded_bytes: 512,
            },
            max_depth: 4,
            max_output_objects: 4,
        };
        let project = ProjectId::from_bytes([1; 16]);
        let mut context =
            OperationContext::new(OperationLimits::default(), &FixedClock, &NeverCancelled)
                .unwrap();
        let shared = ContentId::hash(b"already verified directory");
        let body = ContentId::hash(b"record root");
        let adapter = OpaqueAdapter::new(1024).unwrap();
        let artifact = ProjectArtifact {
            identity: ContentId::hash(b"artifact birth"),
            declaration: AdapterDeclaration {
                project,
                lineage: Vec::new(),
                descriptor: adapter.descriptor().clone(),
            },
            record_root: Some(body),
        }
        .encode_experimental(&mut context)
        .unwrap();
        let artifact_id = ContentId::hash(&artifact);
        let make_directory = |added: bool| {
            let mut entries = vec![
                DirectoryEntry::new(
                    "shared".into(),
                    "shared".into(),
                    DirectoryTarget::Directory(shared),
                )
                .unwrap(),
            ];
            if added {
                for key in ["a", "b"] {
                    entries.push(
                        DirectoryEntry::new(
                            key.into(),
                            key.into(),
                            DirectoryTarget::Artifact(artifact_id),
                        )
                        .unwrap(),
                    );
                }
            }
            ProjectDirectory::new(entries, 4, 64)
                .unwrap()
                .encode_experimental(limits.directory)
                .unwrap()
        };
        let base = make_directory(false);
        let base_id = ContentId::hash(&base);
        let head = make_directory(true);
        let head_id = ContentId::hash(&head);
        let mut reads = Vec::new();
        let planned = plan_experimental_directory_delta(
            project,
            Some(base_id),
            head_id,
            limits,
            &mut context,
            |id, cap| {
                reads.push(id);
                let bytes = if id == base_id {
                    &base
                } else if id == head_id {
                    &head
                } else if id == artifact_id {
                    &artifact
                } else {
                    panic!("unexpected load")
                };
                assert!(bytes.len() <= cap);
                Ok(bytes.clone())
            },
        )
        .unwrap();
        assert_eq!(reads, [head_id, base_id, artifact_id]);
        assert_eq!(
            planned,
            BTreeMap::from([
                (head_id, DirectoryDeltaObject::Directory),
                (
                    artifact_id,
                    DirectoryDeltaObject::Artifact {
                        record_root: Some(body)
                    }
                ),
            ])
        );
        assert!(matches!(
            plan_experimental_directory_delta(
                project,
                None,
                head_id,
                limits,
                &mut context,
                |_, _| Ok(base.clone())
            ),
            Err(Error::Integrity(_))
        ));
    }
}
