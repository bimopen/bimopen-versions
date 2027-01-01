// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{
    MAX_REVISION_BYTES, ProjectInventoryRevision, RevisionEnvelope, StoredRevisionEnvelope,
};
use crate::{
    ContentId, Error, ProjectId, Result,
    revision_graph::{GraphLimits, GraphReport, GraphResult, RevisionStore},
};
use std::{collections::BTreeMap, mem::size_of, time::Duration};

const MAX_ENVELOPE_BYTES: usize = MAX_REVISION_BYTES + 128;
// Logical graph allocation, consistent with the portable graph work budget.
const RETAINED_REVISION_BYTES: usize = 96 + size_of::<ContentId>();
const READ_SCRATCH_BYTES: usize = 2 * MAX_ENVELOPE_BYTES;

enum Task {
    Enter(ContentId),
    Finish(ContentId),
}

/// Verify and list the ancestry of an exact experimental inventory revision.
/// Its directory root and legacy record roots are content edges, not parents.
/// This read-only scan produces no storage, authority, or publication proof.
pub fn walk_experimental_project_history(
    store: &mut impl RevisionStore,
    project: ProjectId,
    head: ContentId,
    limits: GraphLimits,
) -> Result<GraphResult<Vec<ContentId>>> {
    walk_project_history(store, project, head, limits, |bytes, is_head| {
        if !is_head && let Ok(revision) = RevisionEnvelope::decode(bytes) {
            return Ok((revision.project(), revision.parents().to_vec()));
        }
        let revision = ProjectInventoryRevision::decode_experimental(bytes)?;
        Ok((revision.project, revision.parents))
    })
}

/// Walk exact native inventory and legacy model revision parents. The head
/// must be a native inventory revision. Experimental envelopes are rejected.
pub(crate) fn walk_stored_project_history(
    store: &mut impl RevisionStore,
    project: ProjectId,
    head: ContentId,
    limits: GraphLimits,
) -> Result<GraphResult<Vec<ContentId>>> {
    walk_project_history(store, project, head, limits, |bytes, is_head| {
        let revision = StoredRevisionEnvelope::decode(bytes)?;
        if is_head && matches!(&revision, StoredRevisionEnvelope::Model(_)) {
            return Err(Error::Integrity(
                "stored inventory history requires an inventory head".into(),
            ));
        }
        let project = revision.project();
        let parents = match revision {
            StoredRevisionEnvelope::Inventory(revision) => revision.parents,
            StoredRevisionEnvelope::Model(revision) => revision.parents().to_vec(),
        };
        Ok((project, parents))
    })
}

fn walk_project_history(
    store: &mut impl RevisionStore,
    project: ProjectId,
    head: ContentId,
    limits: GraphLimits,
    decode: impl Fn(&[u8], bool) -> Result<(ProjectId, Vec<ContentId>)>,
) -> Result<GraphResult<Vec<ContentId>>> {
    let mut report = GraphReport::default();
    let mut pending = Vec::new();
    push(&mut pending, Task::Enter(head), limits, &mut report)?;
    let mut active = BTreeMap::new();
    let mut order = Vec::new();
    let mut elapsed = Duration::ZERO;
    while let Some(task) = pending.pop() {
        check_deadline(store, limits, &mut elapsed)?;
        add(&mut report.work, 1, limits.max_work, "revision graph work")?;
        let id = match task {
            Task::Finish(id) => {
                *active.get_mut(&id).expect("entered revision") = false;
                continue;
            }
            Task::Enter(id) => id,
        };
        match active.get(&id) {
            Some(true) => return Err(Error::Integrity("cycle in project history".into())),
            Some(false) => continue,
            None => {}
        }
        add(
            &mut report.revisions,
            1,
            limits.max_revisions,
            "revision graph revisions",
        )?;
        scratch(pending.len(), READ_SCRATCH_BYTES, limits, &mut report)?;
        let cap = MAX_ENVELOPE_BYTES.min(limits.max_revision_bytes - report.revision_bytes);
        let bytes = store.read_revision(id, cap)?;
        check_deadline(store, limits, &mut elapsed)?;
        if bytes.len() > cap {
            return Err(Error::Limit("revision graph revision bytes"));
        }
        add(
            &mut report.revision_bytes,
            bytes.len(),
            limits.max_revision_bytes,
            "revision graph revision bytes",
        )?;
        if ContentId::hash(&bytes) != id {
            return Err(Error::Integrity(
                "project history revision ID mismatch".into(),
            ));
        }
        let (actual_project, parents) = decode(&bytes, id == head)?;
        if actual_project != project {
            return Err(Error::Integrity("foreign project revision history".into()));
        }
        add(
            &mut report.edges,
            parents.len(),
            limits.max_edges,
            "revision graph edges",
        )?;
        drop(bytes);
        active.insert(id, true);
        order
            .try_reserve(1)
            .map_err(|_| Error::Limit("project history output allocation"))?;
        order.push(id);
        push(&mut pending, Task::Finish(id), limits, &mut report)?;
        for parent in parents.into_iter().rev() {
            push(&mut pending, Task::Enter(parent), limits, &mut report)?;
        }
    }
    check_deadline(store, limits, &mut elapsed)?;
    Ok(GraphResult {
        value: order,
        report,
    })
}

fn check_deadline(
    store: &impl RevisionStore,
    limits: GraphLimits,
    previous: &mut Duration,
) -> Result<()> {
    store.check()?;
    let elapsed = store.elapsed();
    if elapsed < *previous {
        return Err(Error::Invalid(
            "revision graph clock moved backwards".into(),
        ));
    }
    *previous = elapsed;
    if elapsed > limits.max_duration {
        return Err(Error::Limit("revision graph duration"));
    }
    Ok(())
}

fn add(total: &mut usize, amount: usize, max: usize, label: &'static str) -> Result<()> {
    *total = total
        .checked_add(amount)
        .filter(|&value| value <= max)
        .ok_or(Error::Limit(label))?;
    Ok(())
}

fn scratch(
    pending: usize,
    transient: usize,
    limits: GraphLimits,
    report: &mut GraphReport,
) -> Result<()> {
    let bytes = report
        .revisions
        .checked_mul(RETAINED_REVISION_BYTES)
        .and_then(|retained| retained.checked_add(pending.checked_mul(size_of::<Task>())?))
        .and_then(|bytes| bytes.checked_add(transient))
        .filter(|&bytes| bytes <= limits.max_scratch_bytes)
        .ok_or(Error::Limit("revision graph scratch bytes"))?;
    report.scratch_bytes = report.scratch_bytes.max(bytes);
    Ok(())
}

fn push(
    stack: &mut Vec<Task>,
    task: Task,
    limits: GraphLimits,
    report: &mut GraphReport,
) -> Result<()> {
    let mut pending = stack.len();
    add(
        &mut pending,
        1,
        limits.max_pending_work,
        "revision graph pending work",
    )?;
    scratch(
        pending,
        super::MAX_MERGE_PARENTS * size_of::<ContentId>(),
        limits,
        report,
    )?;
    stack
        .try_reserve(1)
        .map_err(|_| Error::Limit("project history pending allocation"))?;
    stack.push(task);
    report.peak_pending_work = report.peak_pending_work.max(pending);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TransactionId, revision::Revision};

    #[derive(Default)]
    struct Store(BTreeMap<ContentId, Vec<u8>>);

    impl RevisionStore for Store {
        fn read_revision(&mut self, id: ContentId, max_bytes: usize) -> Result<Vec<u8>> {
            let bytes = self.0.get(&id).ok_or(Error::Missing(id))?;
            if bytes.len() > max_bytes {
                return Err(Error::Limit("fixture revision bytes"));
            }
            Ok(bytes.clone())
        }

        fn elapsed(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn traverses_mixed_history_without_loading_content_edges() {
        let project = ProjectId::from_bytes([1; 16]);
        let request = ContentId::hash(b"request");
        let legacy = RevisionEnvelope::Linear(Revision {
            project,
            request,
            transaction: TransactionId::from_bytes([1; 16]),
            message: "Initial model".into(),
            root: Some(ContentId::hash(b"record root is not in this store")),
            parent: None,
        })
        .encode()
        .unwrap();
        let base = ContentId::hash(&legacy);
        let transition = ProjectInventoryRevision {
            project,
            request,
            transaction: TransactionId::from_bytes([2; 16]),
            message: "First inventory".into(),
            directory_root: ContentId::hash(b"directory root is not in this store"),
            parents: vec![base],
        }
        .encode_experimental()
        .unwrap();
        let head = ContentId::hash(&transition);
        let mut store = Store(BTreeMap::from([(head, transition), (base, legacy)]));
        let result =
            walk_experimental_project_history(&mut store, project, head, GraphLimits::default())
                .unwrap();
        assert_eq!(result.value, [head, base]);
        assert_eq!(result.report.edges, 1);
        assert!(matches!(
            walk_experimental_project_history(
                &mut store,
                project,
                head,
                GraphLimits {
                    max_revisions: 1,
                    ..GraphLimits::default()
                }
            ),
            Err(Error::Limit("revision graph revisions"))
        ));
        store.0.remove(&base);
        assert!(matches!(
            walk_experimental_project_history(&mut store, project, head, GraphLimits::default()),
            Err(Error::Missing(id)) if id == base
        ));
    }
}
