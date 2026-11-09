// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Protected creation and exact retained genesis lookup.

use super::*;
use crate::{
    Change, CommitRequest, ElementId, MaintenanceLimits, Receipt, Revision, TransactionId,
    WriteStats,
    native_write::NativeWrite,
    rebase_writer_limits::{WriterBudget, request_encoder_scratch},
    repository::TRANSACTIONS,
    workflow::{Record, encode},
};
use redb::Durability;
use sha2::{Digest, Sha256};
use std::mem::size_of;

pub(super) const MESSAGE: &str = "Start generic workflow";
const WIDTH: usize = 3;
const RESERVED: [&[u8]; WIDTH] = [b"context", b"inputs", b"state"];

pub(super) struct Genesis {
    request: CommitRequest,
    fingerprint: ContentId,
    charge: u64,
}

impl Genesis {
    pub(super) fn prepare(
        (project, core): (crate::ProjectId, crate::Limits),
        plan: Plan<'_>,
        [context_bytes, inputs_bytes]: [&[u8]; 2],
        transaction: TransactionId,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        budget: &WriterBudget,
    ) -> Result<Self> {
        let branch = match plan.context().roles {
            Roles::Integration { workspace, .. } | Roles::LinearReplay { workspace, .. } => {
                workspace
            }
        };
        if core.max_changes < WIDTH || core.max_message_bytes < MESSAGE.len() {
            return Err(Error::Limit("workflow genesis request shape"));
        }
        let state = encode(Record::State(plan.initial_state()), cx)?;
        let sizes = [context_bytes.len(), inputs_bytes.len(), state.len()];
        let total: usize = sizes.iter().sum();
        if total > core.max_commit_bytes
            || sizes.into_iter().any(|size| {
                size > core.max_value_bytes || (size as u64) + 4 > limits.max_object_bytes
            })
        {
            return Err(Error::Limit("workflow genesis value bytes"));
        }
        // The codec bounds all three values and the portable branch name.
        let copy_bytes = context_bytes.len() + inputs_bytes.len() + branch.len() + MESSAGE.len();
        let charge = (total
            + branch.len()
            + MESSAGE.len()
            + size_of::<Self>()
            + WIDTH * size_of::<Change>()) as u64;
        budget.reserve(charge)?;
        cx.charge_output(copy_bytes)?;
        cx.charge_work(copy_bytes)?;
        cx.reserve_staging(copy_bytes)?;
        let result = (|| {
            let keys = RESERVED.map(workspace_key);
            let mut sorted = keys;
            sorted.sort_unstable();
            if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err(Error::Integrity("workflow workspace key collision".into()));
            }
            let changes = keys
                .into_iter()
                .zip([context_bytes.to_vec(), inputs_bytes.to_vec(), state])
                .map(|(element, value)| Change {
                    element,
                    expected: None,
                    value: Some(value),
                })
                .collect();
            Ok(CommitRequest {
                branch: branch.into(),
                transaction,
                expected_head: None,
                changes,
                message: MESSAGE.into(),
            })
        })();
        cx.release_staging(copy_bytes)?;
        let request = result?;
        let scratch = request_encoder_scratch(&request, core)?;
        budget.reserve(scratch)?;
        cx.charge_work(scratch as usize)?;
        let bytes = crate::draft::request_bytes(project, &request, core)?;
        let mut hash = Sha256::new();
        hash.update(b"gitb/workflow-guarded-request/v1\0");
        hash.update([0, plan.inputs().kind().tag()]);
        hash.update(plan.context_id().as_bytes());
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(&bytes);
        let fingerprint = ContentId::from_bytes(hash.finalize().into());
        drop(bytes);
        budget.release(scratch)?;
        cx.check()?;
        Ok(Self {
            request,
            fingerprint,
            charge,
        })
    }

    pub(super) fn release(self, budget: &WriterBudget) -> Result<()> {
        let charge = self.charge;
        drop(self);
        budget.release(charge)
    }
}

pub(super) fn workspace_key(tag: &[u8]) -> ElementId {
    let mut hash = Sha256::new();
    hash.update(b"gitb/workflow-workspace-key/v1\0");
    hash.update(tag);
    ElementId::from_bytes(
        hash.finalize()[..16]
            .try_into()
            .expect("fixed digest prefix"),
    )
}

impl Repository {
    /// Create the workspace and, for replay, the candidate and archive refs
    /// in one protected native transaction. Retained success precedes live
    /// creation predicates and never writes or rewinds a ref.
    pub fn start_workflow(
        &self,
        prepared: &PreparedWorkflowStart<'_, '_>,
        transaction: TransactionId,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Receipt> {
        self.start_workflow_observed(prepared, transaction, limits, cx, || Ok(()))
    }

    pub(super) fn start_workflow_observed(
        &self,
        prepared: &PreparedWorkflowStart<'_, '_>,
        transaction: TransactionId,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
        before_writer: impl FnOnce() -> Result<()>,
    ) -> Result<Receipt> {
        let start = Instant::now();
        prepared.check_handle(self)?;
        let budget = WriterBudget::new(limits, start)?;
        let plan = prepared.plan;
        let genesis = Genesis::prepare(
            (self.project(), self.draft_limits()),
            plan,
            [prepared.context_bytes, prepared.inputs_bytes],
            transaction,
            limits,
            cx,
            &budget,
        )?;
        let selected = selected_roots(plan);
        {
            let read = self.db.begin_read()?;
            let actual = capture(&read, self, plan)?;
            prepared
                .capabilities
                .check(actual.project, actual.profile)?;
            if let Some(receipt) = retained_at(
                self.project(),
                &read,
                actual.profile,
                &genesis,
                &budget,
                limits,
            )? {
                genesis.release(&budget)?;
                budget.finish()?;
                return Ok(receipt);
            }
            check_start_refs(&read.open_table(REFS)?, plan)?;
            let mut closure = limits;
            closure.max_duration = closure
                .max_duration
                .min(start.elapsed().saturating_add(cx.remaining_duration()?))
                .min(budget.typed_limits().max_duration);
            crate::verification::verify_selected_revisions(
                &read,
                self.project(),
                &selected,
                closure,
                start,
            )?;
        }
        cx.check()?;
        before_writer()?;
        let mut write = self.db.begin_write()?;
        write.set_durability(Durability::Immediate)?;
        write.set_two_phase_commit(true);
        let profile = check_writer(self, &write, prepared.capabilities)?;
        crate::ref_namespace::ensure_model_write(&write, profile, transaction)?;
        if let Some(id) = receipt_id(
            &write.open_table(TRANSACTIONS)?,
            genesis.request.transaction,
            genesis.fingerprint,
            &budget,
        )? {
            let receipt = verify_genesis(
                self.project(),
                &write.open_table(OBJECTS)?,
                id,
                &genesis,
                &budget,
                limits,
            )?;
            genesis.release(&budget)?;
            budget.finish()?;
            return Ok(receipt);
        }

        check_selected_roots(self, &write, profile, selected, limits, &budget)?;
        {
            let mut refs = write.open_table(REFS)?;
            let ref_count = match plan.inputs() {
                Inputs::Integration(_) => 3,
                Inputs::LinearReplay(replay) => {
                    4 + u64::from(matches!(replay.onto, Onto::Observed { .. }))
                }
            };
            budget.rows(ref_count)?;
            check_start_refs(&refs, plan)?;
            if let (
                Roles::LinearReplay {
                    candidate, archive, ..
                },
                Inputs::LinearReplay(replay),
            ) = (plan.context().roles, plan.inputs())
            {
                refs.insert(candidate, replay.onto.revision().as_bytes().as_slice())?;
                refs.insert(archive, replay.original_tip.as_bytes().as_slice())?;
            }
            refs.insert(genesis.request.branch.as_str(), &[][..])?;
        }
        let receipt = crate::rebase_store::stage_workspace_with_width(
            self,
            &write,
            &genesis.request,
            genesis.fingerprint,
            &budget,
            &mut tree::EditBudget::default(),
            WIDTH,
        )?;
        if receipt.replayed {
            return Err(Error::Integrity(
                "workflow genesis receipt changed in writer".into(),
            ));
        }
        genesis.release(&budget)?;
        budget.finish()?;
        write.commit()?;
        Ok(receipt)
    }

    /// Find and verify an exact guarded genesis in a pinned read after reopen,
    /// even when current branches have advanced. An absent receipt is a miss.
    pub fn retained_workflow_start(
        &self,
        context_bytes: &[u8],
        inputs_bytes: &[u8],
        transaction: TransactionId,
        limits: MaintenanceLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<Option<Receipt>> {
        let start = Instant::now();
        let plan = Plan::decode(context_bytes, inputs_bytes, cx)?;
        let budget = WriterBudget::new(limits, start)?;
        let genesis = Genesis::prepare(
            (self.project(), self.draft_limits()),
            plan,
            [context_bytes, inputs_bytes],
            transaction,
            limits,
            cx,
            &budget,
        )?;
        let read = self.db.begin_read()?;
        let capabilities = capture(&read, self, plan)?;
        let receipt = retained_at(
            self.project(),
            &read,
            capabilities.profile,
            &genesis,
            &budget,
            limits,
        )?;
        genesis.release(&budget)?;
        budget.finish()?;
        cx.check()?;
        Ok(receipt)
    }
}

fn selected_roots(plan: Plan<'_>) -> [ContentId; 3] {
    match plan.inputs() {
        Inputs::Integration(e) => [e.base, e.ours, e.theirs],
        Inputs::LinearReplay(r) => [r.boundary, r.original_tip, r.onto.revision()],
    }
}

pub(super) fn check_writer(
    repository: &Repository,
    tx: &NativeWrite,
    expected: LocalDraftCapabilities,
) -> Result<Profile> {
    let profile = schema::write_profile(tx)?;
    expected.check(repository.project(), profile)?;
    if tx
        .open_table(META)?
        .get("project")?
        .is_none_or(|row| row.value() != repository.project().as_bytes())
    {
        return Err(Error::Integrity("workflow writer project mismatch".into()));
    }
    Ok(profile)
}

fn check_selected_roots(
    repository: &Repository,
    tx: &NativeWrite,
    profile: Profile,
    selected: [ContentId; 3],
    limits: MaintenanceLimits,
    budget: &WriterBudget,
) -> Result<()> {
    let scratch = (2 * MAX_REVISION_BYTES) as u64;
    budget.reserve(scratch)?;
    let table = tx.open_table(OBJECTS)?;
    for id in selected {
        budget.fetch(0)?;
        let bytes = revision_bytes_preflight(
            &table,
            id,
            profile.has_dag(),
            MAX_REVISION_BYTES.min(usize::try_from(limits.max_object_bytes).unwrap_or(usize::MAX)),
            |bytes| budget.immutable_bytes(bytes as u64),
        )?;
        if RevisionEnvelope::decode(&bytes)?.project() != repository.project() {
            return Err(Error::Integrity("foreign workflow writer revision".into()));
        }
    }
    budget.release(scratch)
}

pub(super) fn retained_at(
    project: crate::ProjectId,
    read: &ReadTransaction,
    profile: Profile,
    genesis: &Genesis,
    budget: &WriterBudget,
    limits: MaintenanceLimits,
) -> Result<Option<Receipt>> {
    crate::ref_namespace::ensure_model_read(read, profile, genesis.request.transaction)?;
    let Some(id) = receipt_id(
        &read.open_table(TRANSACTIONS)?,
        genesis.request.transaction,
        genesis.fingerprint,
        budget,
    )?
    else {
        return Ok(None);
    };
    verify_genesis(
        project,
        &read.open_table(OBJECTS)?,
        id,
        genesis,
        budget,
        limits,
    )
    .map(Some)
}

pub(super) fn receipt_id(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    transaction: TransactionId,
    fingerprint: ContentId,
    budget: &WriterBudget,
) -> Result<Option<ContentId>> {
    let Some((actual, id)) = read_receipt(table, transaction, budget)? else {
        return Ok(None);
    };
    if actual != fingerprint {
        return Err(Error::TransactionReused);
    }
    Ok(Some(id))
}

pub(super) fn read_receipt(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    transaction: TransactionId,
    budget: &WriterBudget,
) -> Result<Option<(ContentId, ContentId)>> {
    budget.fetch(0)?;
    budget.rows(1)?;
    let Some(row) = table.get(transaction.as_bytes().as_slice())? else {
        return Ok(None);
    };
    let bytes = row.value();
    budget.immutable_bytes(bytes.len() as u64)?;
    if bytes.len() != 64 {
        return Err(Error::Integrity(
            "invalid workflow transaction receipt".into(),
        ));
    }
    Ok(Some((
        ContentId::from_bytes(bytes[..32].try_into().expect("fixed receipt fingerprint")),
        ContentId::from_bytes(bytes[32..].try_into().expect("fixed receipt revision")),
    )))
}

fn verify_genesis<T: ReadableTable<&'static [u8], &'static [u8]>>(
    project: crate::ProjectId,
    table: &T,
    id: ContentId,
    genesis: &Genesis,
    budget: &WriterBudget,
    limits: MaintenanceLimits,
) -> Result<Receipt> {
    let scratch = 16 << 10;
    budget.reserve(scratch)?;
    let mut verifier = GenesisObjects {
        table,
        budget,
        max_bytes: limits.max_object_bytes,
        reads: 0,
    };
    let mut rows = [(
        ElementId::from_bytes([0; 16]),
        ContentId::from_bytes([0; 32]),
    ); WIDTH];
    for (row, change) in rows.iter_mut().zip(&genesis.request.changes) {
        let value = change.value.as_deref().expect("genesis only inserts");
        let blob = Repository::blob_id(value);
        verifier.expect(blob, &[&[b'G', b'B', 1, codec::BLOB], value])?;
        *row = (change.element, blob);
    }
    rows.sort_unstable_by_key(|row| row.0);
    let root = tree::build(&mut verifier, &rows)?;
    let expected = Revision {
        project,
        transaction: genesis.request.transaction,
        parent: None,
        root,
        request: genesis.fingerprint,
        message: MESSAGE.into(),
    }
    .encode();
    if ContentId::hash(&expected) != id {
        return Err(Error::Integrity(
            "workflow genesis revision identity mismatch".into(),
        ));
    }
    verifier.expect(id, &[&expected])?;
    let reads = verifier.reads;
    budget.release(scratch)?;
    Ok(Receipt {
        revision: id,
        replayed: true,
        durability: "local-durable",
        attribution: "unattributed-draft",
        stats: WriteStats {
            objects_read: reads,
            ..WriteStats::default()
        },
    })
}

struct GenesisObjects<'a, T> {
    table: &'a T,
    budget: &'a WriterBudget,
    max_bytes: u64,
    reads: u64,
}
impl<T: ReadableTable<&'static [u8], &'static [u8]>> GenesisObjects<'_, T> {
    fn expect(&mut self, id: ContentId, parts: &[&[u8]]) -> Result<()> {
        self.budget.fetch(0)?;
        let row = self
            .table
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        if bytes.len() as u64 > self.max_bytes {
            return Err(Error::Limit("workflow retained object bytes"));
        }
        self.budget.immutable_bytes(bytes.len() as u64)?;
        let mut remaining = bytes;
        for part in parts {
            remaining = remaining
                .strip_prefix(*part)
                .ok_or_else(|| Error::Integrity("workflow genesis object bytes differ".into()))?;
        }
        if !remaining.is_empty() {
            return Err(Error::Integrity(
                "workflow genesis object has trailing bytes".into(),
            ));
        }
        self.reads += 1;
        Ok(())
    }
}
impl<T: ReadableTable<&'static [u8], &'static [u8]>> tree::Objects for GenesisObjects<'_, T> {
    fn get(&mut self, _: ContentId) -> Result<Vec<u8>> {
        Err(Error::Integrity(
            "unexpected workflow genesis structural read".into(),
        ))
    }

    fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
        self.budget.delta_work(1)?;
        let id = ContentId::hash(bytes);
        self.expect(id, &[bytes])?;
        Ok(id)
    }
}
