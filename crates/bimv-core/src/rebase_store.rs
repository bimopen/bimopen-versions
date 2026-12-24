// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Guarded opaque rebase transitions through one protected native writer.
//! Generic correspondence is separate from adapter validity and user authority.
use crate::{
    CommitRequest, ContentId, Error, MaintenanceLimits, Receipt, Repository, Result, Revision,
    TransactionId,
    native_write::NativeWrite,
    rebase_data::{
        MappingOutcome, RebaseDecision, RebaseMapping, RebasePhase, RebasePlan, RebaseState,
        RebaseStepContext, SkipReason,
    },
    rebase_guarded::{self, GuardedRebaseContext, RebasePurpose},
    rebase_request::{self, DecisionPreimage},
    rebase_verification::{RebaseAudit, WorkspaceRequestMode},
    rebase_writer_limits::{
        WriterBudget, decision_encoded_len, plan_encoded_len, request_encoder_scratch,
    },
    ref_event::{MAX_REF_GUARDS, RefGuard, RefState, RefUpdateEvent},
    repository::{META, OBJECTS, REFS, TRANSACTIONS, read_head},
    schema::Profile,
    tree::{self, Objects},
};
use redb::{Durability, ReadableTable};
use std::{collections::BTreeMap, mem::size_of, time::Instant};

/// Same-handle generic source/onto closure and exact format. Not native validity.
pub struct PreparedRebaseStart<'repo> {
    repository: &'repo Repository,
    profile: Profile,
    plan: RebasePlan,
    limits: MaintenanceLimits,
}
/// Exact guarded Active/Ready immutable history. No mutable public proof fields.
pub struct PreparedRebaseWorkspace<'repo> {
    repository: &'repo Repository,
    profile: Profile,
    genesis: ContentId,
    checkpoint: ContentId,
    plan: RebasePlan,
    state: RebaseState,
    decision: Option<RebaseDecision>,
    old_delta: Option<ContentId>,
    limits: MaintenanceLimits,
}

/// Read-only data from one retained guarded checkpoint. The underlying
/// checkpoint data cannot be used as a prepared write.
pub struct RetainedRebaseInspection<'repo> {
    workspace: PreparedRebaseWorkspace<'repo>,
    publication: Option<RefUpdateEvent>,
}

impl RetainedRebaseInspection<'_> {
    pub fn genesis(&self) -> ContentId {
        self.workspace.genesis()
    }

    pub fn checkpoint(&self) -> ContentId {
        self.workspace.checkpoint()
    }

    pub fn plan(&self) -> &RebasePlan {
        self.workspace.plan()
    }

    pub fn state(&self) -> &RebaseState {
        self.workspace.state()
    }

    pub fn retained_decision(&self) -> Option<&RebaseDecision> {
        self.workspace.retained_decision()
    }

    /// Diagnostic Active-step context; never a prepared write.
    pub fn step_context(&self, adapter_context_commitment: ContentId) -> Result<RebaseStepContext> {
        self.workspace.step_context(adapter_context_commitment)
    }

    /// The verified original event for a Published checkpoint.
    pub fn publication(&self) -> Option<&RefUpdateEvent> {
        self.publication.as_ref()
    }
}
fn add(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b).ok_or(Error::Limit("rebase writer bytes"))
}
fn mul(a: u64, b: u64) -> Result<u64> {
    a.checked_mul(b).ok_or(Error::Limit("rebase writer bytes"))
}
fn writable(profile: Profile) -> Result<()> {
    if profile != Profile::RefDraft {
        return Err(Error::Invalid(
            "guarded rebase requires local draft reference-event capability".into(),
        ));
    }
    Ok(())
}
impl PreparedRebaseWorkspace<'_> {
    pub fn plan(&self) -> &RebasePlan {
        &self.plan
    }
    pub fn state(&self) -> &RebaseState {
        &self.state
    }
    /// Borrow the audited current Active-step decision, when one exists.
    /// Its workspace_predecessor is the historical introduction predecessor,
    /// which can differ from this preparation's checkpoint. This public data
    /// is not native validity or a prepared-operation certificate. Terminal and
    /// Ready preparations have no current Active-step decision.
    pub fn retained_decision(&self) -> Option<&RebaseDecision> {
        self.decision.as_ref()
    }
    pub fn genesis(&self) -> ContentId {
        self.genesis
    }
    pub fn checkpoint(&self) -> ContentId {
        self.checkpoint
    }
    pub(crate) fn limits(&self) -> MaintenanceLimits {
        self.limits
    }
    pub(crate) fn check(&self, repository: &Repository) -> Result<Profile> {
        if !std::ptr::eq(repository, self.repository) {
            return Err(Error::Invalid(
                "rebase workspace belongs to another handle".into(),
            ));
        }
        writable(self.profile)?;
        Ok(self.profile)
    }
    pub(crate) fn writer_budget(&self, start: Instant) -> Result<WriterBudget> {
        let budget = WriterBudget::new(self.limits, start)?;
        budget.reserve(add(
            plan_encoded_len(&self.plan)?,
            (size_of::<RebasePlan>() + size_of::<RebaseState>() + size_of::<RebaseDecision>())
                as u64,
        )?)?;
        if let Some(decision) = &self.decision {
            budget.retain_decision(decision.payload.len() as u64)?;
        }
        Ok(budget)
    }
    /// Adapter commitment is opaque input, not a certificate of native validity.
    pub fn step_context(&self, adapter_context_commitment: ContentId) -> Result<RebaseStepContext> {
        if self.state.phase != RebasePhase::Active {
            return Err(Error::Invalid("rebase step requires Active state".into()));
        }
        let index = self.state.next_index;
        Ok(RebaseStepContext {
            project: self.plan.project,
            operation: self.plan.operation,
            plan: self.state.plan,
            selected_range_commitment: self.plan.selected_range_commitment,
            index,
            original: self.plan.sources[index as usize],
            original_parent: if index == 0 {
                self.plan.boundary
            } else {
                self.plan.sources[index as usize - 1]
            },
            mapped_parent: self.state.mapped_tip,
            workspace_predecessor: self.checkpoint,
            old_delta_commitment: self
                .old_delta
                .ok_or_else(|| Error::Integrity("missing prepared original delta".into()))?,
            adapter_context_commitment,
        })
    }
    fn decision(&self) -> Result<DecisionPreimage<'_>> {
        let decision = self
            .decision
            .as_ref()
            .ok_or_else(|| Error::Invalid("rebase step has no retained decision".into()))?;
        Ok(DecisionPreimage {
            predecessor: decision.context.workspace_predecessor,
            decision,
        })
    }
    fn mapping(&self, outcome: MappingOutcome) -> Result<RebaseMapping> {
        let decision = self.decision()?;
        let c = &decision.decision.context;
        let mapping = RebaseMapping {
            project: self.plan.project,
            operation: self.plan.operation,
            plan: self.state.plan,
            index: self.state.next_index,
            original: c.original,
            original_parent: c.original_parent,
            mapped_parent: self.state.mapped_tip,
            decision_blob_id: decision.decision.blob_id()?,
            old_delta_commitment: c.old_delta_commitment,
            outcome,
        };
        mapping.validate_for(&self.plan)?;
        Ok(mapping)
    }
}
pub(crate) fn check_project(
    tx: &NativeWrite,
    repository: &Repository,
    expected: Profile,
) -> Result<()> {
    let actual = crate::schema::write_profile(tx)?;
    writable(actual)?;
    if actual != expected {
        return Err(Error::Invalid(
            "native repository capability changed; reopening required".into(),
        ));
    }
    if tx
        .open_table(META)?
        .get("project")?
        .is_none_or(|row| row.value() != repository.project().as_bytes())
    {
        return Err(Error::Integrity("guarded rebase project mismatch".into()));
    }
    Ok(())
}
pub(crate) fn check_guards(tx: &NativeWrite, expected: &[RefGuard]) -> Result<()> {
    check_ref_table(&tx.open_table(REFS)?, expected)
}
pub(crate) fn check_ref_table(
    refs: &impl ReadableTable<&'static str, &'static [u8]>,
    expected: &[RefGuard],
) -> Result<()> {
    for guard in expected {
        let actual = match refs.get(guard.branch.as_str())? {
            None => RefState::Absent,
            Some(row) => match read_head(row.value())? {
                None => RefState::PresentEmpty,
                Some(id) => RefState::Present(id),
            },
        };
        if actual != guard.state {
            return Err(Error::HeadChanged);
        }
    }
    Ok(())
}
fn retained(
    tx: &NativeWrite,
    profile: Profile,
    request: &CommitRequest,
    fingerprint: ContentId,
    budget: &WriterBudget,
) -> Result<Option<ContentId>> {
    crate::ref_namespace::ensure_model_write(tx, profile, request.transaction)?;
    budget.fetch(0)?;
    budget.rows(1)?;
    let table = tx.open_table(TRANSACTIONS)?;
    let Some(row) = table.get(request.transaction.as_bytes().as_slice())? else {
        return Ok(None);
    };
    let bytes = row.value();
    budget.immutable_bytes(bytes.len() as u64)?;
    if bytes.len() != 64 {
        return Err(Error::Integrity(
            "invalid guarded transaction receipt".into(),
        ));
    }
    if &bytes[..32] != fingerprint.as_bytes() {
        return Err(Error::TransactionReused);
    }
    Ok(Some(ContentId::from_bytes(
        bytes[32..].try_into().expect("fixed receipt"),
    )))
}
fn template_scratch(plan: &RebasePlan, decision: Option<&RebaseDecision>) -> Result<u64> {
    let mut bytes = add(128 << 10, mul(2, plan_encoded_len(plan)?)?)?;
    if let Some(decision) = decision {
        bytes = add(bytes, mul(2, decision_encoded_len(decision)?)?)?;
    }
    Ok(bytes)
}
fn fingerprint(
    repository: &Repository,
    request: &CommitRequest,
    context: &GuardedRebaseContext,
    budget: &WriterBudget,
) -> Result<ContentId> {
    let scratch = request_encoder_scratch(request, repository.draft_limits())?;
    budget.reserve(scratch)?;
    let result =
        rebase_guarded::guarded_request_commitment(context, request, repository.draft_limits())?;
    budget.release(scratch)?;
    Ok(result)
}
fn context(prepared: &PreparedRebaseWorkspace<'_>, purpose: RebasePurpose) -> GuardedRebaseContext {
    GuardedRebaseContext {
        purpose,
        project: prepared.plan.project,
        operation: prepared.plan.operation,
        plan: prepared.state.plan,
        genesis: Some(prepared.genesis),
        workspace_predecessor: Some(prepared.checkpoint),
    }
}
fn check_values(request: &CommitRequest, limits: MaintenanceLimits) -> Result<()> {
    for change in &request.changes {
        if change
            .value
            .as_ref()
            .is_some_and(|v| v.len() as u64 + 4 > limits.max_object_bytes)
        {
            return Err(Error::Limit("rebase value bytes"));
        }
    }
    Ok(())
}

// Prediction retains only generated structural nodes. Values are hashed from
// borrowed inputs and later compared against borrowed native access guards.
struct NodeOverlay<T> {
    table: T,
    nodes: BTreeMap<ContentId, Vec<u8>>,
    charge: u64,
    budget: WriterBudget,
}
impl<T: ReadableTable<&'static [u8], &'static [u8]>> Objects for NodeOverlay<T> {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        self.budget.delta_work(1)?;
        if let Some(bytes) = self.nodes.get(&id) {
            return Ok(bytes.clone());
        }
        self.budget.fetch(0)?;
        let row = self
            .table
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let bytes = row.value();
        if bytes.len() > 118
            || bytes.get(..4) != Some(&[b'G', b'B', 1, crate::codec::NODE])
            || ContentId::hash(bytes) != id
        {
            return Err(Error::Integrity("invalid rebase predictor node".into()));
        }
        self.budget.immutable_bytes(bytes.len() as u64)?;
        Ok(bytes.to_vec())
    }
    fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
        self.budget.delta_work(1)?;
        if bytes.len() > 118 || bytes.get(..4) != Some(&[b'G', b'B', 1, crate::codec::NODE]) {
            return Err(Error::Integrity(
                "unexpected generated rebase structure".into(),
            ));
        }
        let id = ContentId::hash(bytes);
        if let Some(old) = self.nodes.get(&id) {
            if old != bytes {
                return Err(Error::Integrity("rebase node identity collision".into()));
            }
            return Ok(id);
        }
        let charge = add(bytes.len() as u64, (32 + size_of::<Vec<u8>>()) as u64)?;
        self.budget.reserve(charge)?;
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(bytes.len())
            .map_err(|_| Error::Limit("rebase node allocation"))?;
        owned.extend_from_slice(bytes);
        self.charge = add(self.charge, charge)?;
        self.nodes.insert(id, owned);
        Ok(id)
    }
}
pub(crate) fn stage_workspace(
    repository: &Repository,
    tx: &NativeWrite,
    request: &CommitRequest,
    fp: ContentId,
    budget: &WriterBudget,
    shape: &mut tree::EditBudget,
) -> Result<Receipt> {
    stage_workspace_with_width(repository, tx, request, fp, budget, shape, 2)
}

pub(crate) fn stage_workspace_with_width(
    repository: &Repository,
    tx: &NativeWrite,
    request: &CommitRequest,
    fp: ContentId,
    budget: &WriterBudget,
    shape: &mut tree::EditBudget,
    max_changes: usize,
) -> Result<Receipt> {
    if request.changes.len() > max_changes {
        return Err(Error::Invalid(
            "unexpected workspace transition width".into(),
        ));
    }
    // Parent metadata, one node buffer, sorting and writer value buffer; reserve
    // before decoder/encoder copies. The template itself is caller-precharged.
    let transient = add(
        16 << 10,
        request
            .changes
            .iter()
            .filter_map(|c| c.value.as_ref())
            .map(|v| v.len() as u64 + 4)
            .max()
            .unwrap_or(0),
    )?;
    budget.reserve(transient)?;
    let mut overlay = NodeOverlay {
        table: tx.open_table(OBJECTS)?,
        nodes: BTreeMap::new(),
        charge: 0,
        budget: budget.clone(),
    };
    let mut root = match request.expected_head {
        None => None,
        Some(id) => {
            budget.fetch(0)?;
            let row = overlay
                .table
                .get(id.as_bytes().as_slice())?
                .ok_or(Error::Missing(id))?;
            let raw = row.value();
            if raw.len() > crate::revision::MAX_LINEAR_REVISION_BYTES {
                return Err(Error::Integrity("oversized workspace predecessor".into()));
            }
            budget.immutable_bytes(raw.len() as u64)?;
            if ContentId::hash(raw) != id {
                return Err(Error::Integrity(
                    "workspace predecessor hash mismatch".into(),
                ));
            }
            let parent = crate::RevisionEnvelope::decode(raw)?;
            if parent.project() != repository.project() {
                return Err(Error::Integrity("foreign workspace predecessor".into()));
            }
            if parent.is_merge() {
                return Err(Error::Integrity(
                    "workspace predecessor cannot have merge parents".into(),
                ));
            }
            budget.model_edges(parent.parents().len() as u64)?;
            parent.root()
        }
    };
    root = predict_workspace_root(&mut overlay, root, request, budget)?;
    let expected = ContentId::hash(
        &Revision {
            project: repository.project(),
            transaction: request.transaction,
            parent: request.expected_head,
            root,
            request: fp,
            message: request.message.clone(),
        }
        .encode(),
    );
    // Release the native table handle before the core writer opens it. The
    // generated nodes remain charged throughout staging and readback.
    let NodeOverlay {
        table,
        nodes,
        charge,
        budget: helper,
    } = overlay;
    drop(table);
    drop(helper);
    let receipt = repository.draft_in_transaction_budgeted(tx, request, fp, shape, budget)?;
    let table = tx.open_table(OBJECTS)?;
    if receipt.revision != expected {
        return Err(Error::Integrity("guarded workspace result mismatch".into()));
    }
    verify_workspace_objects(&table, &nodes, root, request, budget)?;
    drop(table);
    drop(nodes);
    budget.release(charge)?;
    budget.release(transient)?;
    Ok(receipt)
}

fn predict_workspace_root<T: ReadableTable<&'static [u8], &'static [u8]>>(
    overlay: &mut NodeOverlay<T>,
    mut root: Option<ContentId>,
    request: &CommitRequest,
    budget: &WriterBudget,
) -> Result<Option<ContentId>> {
    let mut changes: Vec<_> = request.changes.iter().collect();
    changes.sort_unstable_by_key(|c| c.element);
    for change in &changes {
        budget.rows(1)?;
        if tree::get(overlay, root, change.element)? != change.expected {
            return Err(Error::Precondition(change.element.to_string()));
        }
    }
    let empty = root.is_none();
    let mut initial = Vec::new();
    let mut prediction_shape = tree::EditBudget::default();
    for change in changes {
        let value = change.value.as_ref().map(|v| Repository::blob_id(v));
        if empty {
            if let Some(value) = value {
                initial.push((change.element, value));
            }
        } else {
            root =
                tree::set_with_budget(overlay, root, change.element, value, &mut prediction_shape)?;
        }
    }
    if empty {
        root = tree::build(overlay, &initial)?;
    }
    drop(initial);
    Ok(root)
}

fn verify_workspace_objects<T: ReadableTable<&'static [u8], &'static [u8]>>(
    table: &T,
    nodes: &BTreeMap<ContentId, Vec<u8>>,
    root: Option<ContentId>,
    request: &CommitRequest,
    budget: &WriterBudget,
) -> Result<()> {
    for change in &request.changes {
        if let Some(value) = &change.value {
            budget.fetch(0)?;
            let id = Repository::blob_id(value);
            let row = table
                .get(id.as_bytes().as_slice())?
                .ok_or(Error::Missing(id))?;
            let raw = row.value();
            budget.immutable_bytes(raw.len() as u64)?;
            if raw.get(..4) != Some(&[b'G', b'B', 1, crate::codec::BLOB])
                || raw.get(4..) != Some(value.as_slice())
            {
                return Err(Error::Integrity("guarded workspace value mismatch".into()));
            }
        }
    }
    // Only generated nodes reachable from the final root are part of the
    // immutable outcome; intermediate editing nodes need not be retained.
    let mut pending = vec![root];
    while let Some(item) = pending.pop() {
        let Some(id) = item else { continue };
        if let Some(bytes) = nodes.get(&id) {
            budget.fetch(0)?;
            let row = table
                .get(id.as_bytes().as_slice())?
                .ok_or(Error::Missing(id))?;
            budget.immutable_bytes(row.value().len() as u64)?;
            if row.value() != bytes.as_slice() {
                return Err(Error::Integrity(
                    "guarded workspace structure mismatch".into(),
                ));
            }
            let node = tree::Node::decode(bytes)?;
            pending.push(node.left);
            pending.push(node.right);
        }
    }
    drop(pending);
    Ok(())
}

/// Replay one bounded workspace update against an already checked parent root.
pub(crate) fn verify_workspace_update<T: ReadableTable<&'static [u8], &'static [u8]>>(
    table: T,
    parent_root: Option<ContentId>,
    result_root: Option<ContentId>,
    request: &CommitRequest,
    budget: &WriterBudget,
    width: usize,
) -> Result<()> {
    if request.changes.len() != width {
        return Err(Error::Invalid(
            "unexpected workspace transition width".into(),
        ));
    }
    let transient = 16 << 10;
    budget.reserve(transient)?;
    let mut overlay = NodeOverlay {
        table,
        nodes: BTreeMap::new(),
        charge: 0,
        budget: budget.clone(),
    };
    if predict_workspace_root(&mut overlay, parent_root, request, budget)? != result_root {
        return Err(Error::Integrity(
            "workspace transition result root mismatch".into(),
        ));
    }
    verify_workspace_objects(&overlay.table, &overlay.nodes, result_root, request, budget)?;
    let charge = overlay.charge;
    drop(overlay);
    budget.release(charge)?;
    budget.release(transient)
}

impl Repository {
    pub fn prepare_rebase_start(
        &self,
        plan: &RebasePlan,
        limits: MaintenanceLimits,
    ) -> Result<PreparedRebaseStart<'_>> {
        let start = Instant::now();
        plan.validate()?;
        if plan.project != self.project() {
            return Err(Error::Invalid(
                "rebase plan belongs to another project".into(),
            ));
        }
        let read = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&read)?;
        writable(profile)?;
        let mut typed = limits.rebase_audit;
        typed.max_duration = typed.max_duration.min(limits.max_duration);
        let mut audit =
            RebaseAudit::new(&read, self.project(), typed, limits.max_object_bytes, start)?;
        audit.verify_sources_at(plan)?;
        let mut closure = limits;
        closure.max_duration = typed.max_duration;
        crate::verification::verify_selected_revisions(
            &read,
            self.project(),
            &[plan.original_tip, plan.onto_revision()],
            closure,
            start,
        )?;
        audit.reserve_scratch(add(
            plan_encoded_len(plan)?,
            size_of::<RebasePlan>() as u64,
        )?)?;
        let plan = plan.clone();
        audit.finish()?;
        Ok(PreparedRebaseStart {
            repository: self,
            profile,
            plan,
            limits,
        })
    }
    pub fn start_rebase(
        &self,
        prepared: &PreparedRebaseStart<'_>,
        transaction: TransactionId,
    ) -> Result<Receipt> {
        let start = Instant::now();
        if !std::ptr::eq(self, prepared.repository) {
            return Err(Error::Invalid(
                "rebase start belongs to another handle".into(),
            ));
        }
        let budget = WriterBudget::new(prepared.limits, start)?;
        budget.reserve(add(
            plan_encoded_len(&prepared.plan)?,
            size_of::<RebasePlan>() as u64,
        )?)?;
        let scratch = template_scratch(&prepared.plan, None)?;
        budget.reserve(scratch)?;
        let request = rebase_request::genesis_request(&prepared.plan, transaction)?;
        check_values(&request, prepared.limits)?;
        let context = GuardedRebaseContext {
            purpose: RebasePurpose::Start,
            project: self.project(),
            operation: prepared.plan.operation,
            plan: prepared.plan.id()?,
            genesis: None,
            workspace_predecessor: None,
        };
        let fp = fingerprint(self, &request, &context, &budget)?;
        let mut write = self.db.begin_write()?;
        write.set_durability(Durability::Immediate)?;
        write.set_two_phase_commit(true);
        check_project(&write, self, prepared.profile)?;
        let replayed = retained(&write, prepared.profile, &request, fp, &budget)?.is_some();
        if !replayed {
            let guards = rebase_guarded::start_guards(&prepared.plan)?;
            budget.rows(guards.len() as u64)?;
            check_guards(&write, &guards)?;
            let mut refs = write.open_table(REFS)?;
            refs.insert(
                prepared.plan.candidate.as_str(),
                prepared.plan.onto_revision().as_bytes().as_slice(),
            )?;
            refs.insert(
                prepared.plan.archive.as_str(),
                prepared.plan.original_tip.as_bytes().as_slice(),
            )?;
            refs.insert(prepared.plan.workspace.as_str(), &[][..])?;
        }
        let receipt = stage_workspace(
            self,
            &write,
            &request,
            fp,
            &budget,
            &mut tree::EditBudget::default(),
        )?;
        if receipt.replayed != replayed {
            return Err(Error::Integrity("rebase start retention changed".into()));
        }
        drop(request);
        budget.release(scratch)?;
        budget.finish()?;
        if !replayed {
            write.commit()?;
        }
        Ok(receipt)
    }
    pub fn prepare_rebase_workspace(
        &self,
        genesis: ContentId,
        checkpoint: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<PreparedRebaseWorkspace<'_>> {
        Ok(self
            .read_guarded_rebase_workspace(Some(genesis), checkpoint, limits, false)?
            .ok_or_else(|| Error::Integrity("missing selected rebase workspace".into()))?
            .workspace)
    }

    /// Inspect an exact guarded checkpoint, including an optional retained
    /// reference event and its completion. This works without original live
    /// refs and cannot authorize a write. The selected model and all Present
    /// publication guard closures are checked in the same native read.
    pub fn inspect_guarded_rebase_workspace(
        &self,
        genesis: ContentId,
        checkpoint: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<RetainedRebaseInspection<'_>> {
        self.read_guarded_rebase_workspace(Some(genesis), checkpoint, limits, true)?
            .ok_or_else(|| Error::Integrity("missing selected rebase workspace".into()))
    }

    /// Find and verify the legacy guarded rebase owning this exact checkpoint.
    pub fn inspect_guarded_rebase_checkpoint(
        &self,
        checkpoint: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<Option<RetainedRebaseInspection<'_>>> {
        self.read_guarded_rebase_workspace(None, checkpoint, limits, true)
    }

    fn read_guarded_rebase_workspace(
        &self,
        genesis: Option<ContentId>,
        checkpoint: ContentId,
        limits: MaintenanceLimits,
        inspect: bool,
    ) -> Result<Option<RetainedRebaseInspection<'_>>> {
        let start = Instant::now();
        let read = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&read)?;
        if inspect {
            if !profile.has_ref_events() || !profile.has_dag() {
                if genesis.is_none() {
                    return Ok(None);
                }
                return Err(Error::Invalid(
                    "guarded rebase inspection requires reference-event capability".into(),
                ));
            }
        } else {
            writable(profile)?;
        }
        let mut typed = limits.rebase_audit;
        typed.max_duration = typed.max_duration.min(limits.max_duration);
        let mut audit =
            RebaseAudit::new(&read, self.project(), typed, limits.max_object_bytes, start)?;
        let genesis = match genesis {
            Some(genesis) => genesis,
            None => match audit.discover_workspace_genesis(checkpoint)? {
                Some(genesis) => genesis,
                None => {
                    audit.finish()?;
                    return Ok(None);
                }
            },
        };
        let publication = if inspect {
            audit.publication_at(genesis, checkpoint, profile, limits)?
        } else {
            None
        };
        let prefix = publication
            .as_ref()
            .map_or(checkpoint, |(_, event)| event.request.mapping_checkpoint);
        let checked =
            audit.audit_workspace_at(genesis, prefix, WorkspaceRequestMode::GuardedPurpose)?;
        let (decision, old_delta) = if checked.state.phase == RebasePhase::Active {
            (
                audit.current_decision_at(&checked)?,
                Some(audit.original_delta_at(&checked)?),
            )
        } else {
            (None, None)
        };
        let roots = checked.roots();
        let mut selected = [checkpoint; 4 + MAX_REF_GUARDS];
        selected[..4].copy_from_slice(&roots);
        selected[0] = checkpoint;
        let mut count = roots.len();
        if let Some((_, event)) = &publication {
            audit.verify_published_at(event, &checked, checkpoint)?;
            for guard in &event.request.read_guards {
                if let RefState::Present(revision) = guard.state
                    && revision != prefix
                    && !selected[..count].contains(&revision)
                {
                    audit.require_revision(revision)?;
                    selected[count] = revision;
                    count += 1;
                }
            }
        }
        let mut closure = limits;
        closure.max_duration = typed.max_duration;
        crate::verification::verify_selected_revisions(
            &read,
            self.project(),
            &selected[..count],
            closure,
            start,
        )?;
        audit.finish()?;
        let (state, publication) = match publication {
            Some((state, event)) => (state, Some(event)),
            None => (checked.state, None),
        };
        Ok(Some(RetainedRebaseInspection {
            workspace: PreparedRebaseWorkspace {
                repository: self,
                profile,
                genesis,
                checkpoint,
                plan: checked.plan,
                state,
                decision,
                old_delta,
                limits,
            },
            publication,
        }))
    }
    pub fn record_rebase_decision(
        &self,
        prepared: &PreparedRebaseWorkspace<'_>,
        decision: &RebaseDecision,
        transaction: TransactionId,
    ) -> Result<Receipt> {
        let start = Instant::now();
        let profile = prepared.check(self)?;
        if add(decision_encoded_len(decision)?, 4)? > prepared.limits.max_object_bytes {
            return Err(Error::Limit("rebase decision object bytes"));
        }
        if decision.payload.len() as u64 > prepared.limits.rebase_audit.max_decision_bytes {
            return Err(Error::Limit("rebase decision bytes"));
        }
        if Some(decision.context.old_delta_commitment) != prepared.old_delta {
            return Err(Error::Invalid(
                "decision changes actual original delta".into(),
            ));
        }
        let budget = prepared.writer_budget(start)?;
        let scratch = template_scratch(&prepared.plan, Some(decision))?;
        budget.reserve(scratch)?;
        let previous = prepared.decision.as_ref().map(|d| DecisionPreimage {
            predecessor: d.context.workspace_predecessor,
            decision: d,
        });
        let request = rebase_request::decision_update_request(
            &prepared.plan,
            &prepared.state,
            prepared.checkpoint,
            previous,
            decision,
            transaction,
        )?;
        check_values(&request, prepared.limits)?;
        let fp = fingerprint(
            self,
            &request,
            &context(prepared, RebasePurpose::Decision),
            &budget,
        )?;
        let mut write = self.db.begin_write()?;
        write.set_durability(Durability::Immediate)?;
        write.set_two_phase_commit(true);
        check_project(&write, self, profile)?;
        let replayed = retained(&write, profile, &request, fp, &budget)?.is_some();
        if !replayed {
            let guards = rebase_guarded::workspace_guards(
                &prepared.plan,
                &prepared.state,
                prepared.checkpoint,
            )?;
            budget.rows(guards.len() as u64)?;
            check_guards(&write, &guards)?;
        }
        let receipt = stage_workspace(
            self,
            &write,
            &request,
            fp,
            &budget,
            &mut tree::EditBudget::default(),
        )?;
        if receipt.replayed != replayed {
            return Err(Error::Integrity("rebase decision retention changed".into()));
        }
        drop(request);
        budget.release(scratch)?;
        budget.finish()?;
        if !replayed {
            write.commit()?;
        }
        Ok(receipt)
    }
    /// Abandon an Active/Ready operation by appending only its terminal STATE.
    /// Source, candidate, archive and onto references are never moved or deleted.
    /// Fresh cancellation requires only the exact workspace predecessor; other
    /// references may have advanced independently. Exact retained retries do
    /// not rewind a later workspace head. This does not release an ownership
    /// lease, establish author identity or certify native model validity.
    pub fn cancel_rebase(
        &self,
        prepared: &PreparedRebaseWorkspace<'_>,
        transaction: TransactionId,
    ) -> Result<Receipt> {
        let start = Instant::now();
        let profile = prepared.check(self)?;
        let budget = prepared.writer_budget(start)?;
        let scratch = template_scratch(&prepared.plan, None)?;
        budget.reserve(scratch)?;
        let request = rebase_request::cancellation_request(
            &prepared.plan,
            &prepared.state,
            prepared.checkpoint,
            transaction,
        )?;
        check_values(&request, prepared.limits)?;
        let fp = fingerprint(
            self,
            &request,
            &context(prepared, RebasePurpose::CancelCompletion),
            &budget,
        )?;
        let mut write = self.db.begin_write()?;
        write.set_durability(Durability::Immediate)?;
        write.set_two_phase_commit(true);
        check_project(&write, self, profile)?;
        let replayed = retained(&write, profile, &request, fp, &budget)?.is_some();
        if !replayed {
            let guards = rebase_guarded::cancellation_guards(
                &prepared.plan,
                &prepared.state,
                prepared.checkpoint,
            )?;
            budget.rows(guards.len() as u64)?;
            check_guards(&write, &guards)?;
        }
        let receipt = stage_workspace(
            self,
            &write,
            &request,
            fp,
            &budget,
            &mut tree::EditBudget::default(),
        )?;
        if receipt.replayed != replayed {
            return Err(Error::Integrity(
                "rebase cancellation retention changed".into(),
            ));
        }
        drop(request);
        budget.release(scratch)?;
        budget.finish()?;
        if !replayed {
            write.commit()?;
        }
        Ok(receipt)
    }
    /// Record an explicit opaque Skipped decision. No native no-op or semantic
    /// validity is inferred; adapter consumers must independently qualify it.
    pub fn skip_rebase_step(
        &self,
        prepared: &PreparedRebaseWorkspace<'_>,
        transaction: TransactionId,
    ) -> Result<Receipt> {
        let start = Instant::now();
        let profile = prepared.check(self)?;
        let budget = prepared.writer_budget(start)?;
        let scratch = template_scratch(&prepared.plan, prepared.decision.as_ref())?;
        budget.reserve(scratch)?;
        let mapping = prepared.mapping(MappingOutcome::Skipped {
            equivalent_revision: prepared.state.mapped_tip,
            reason: SkipReason::EmptyResolvedDelta,
        })?;
        let request = rebase_request::mapping_completion_request(
            &prepared.plan,
            &prepared.state,
            prepared.checkpoint,
            prepared.decision()?,
            &mapping,
            transaction,
        )?;
        check_values(&request, prepared.limits)?;
        let fp = fingerprint(
            self,
            &request,
            &context(prepared, RebasePurpose::SkippedCompletion),
            &budget,
        )?;
        let mut write = self.db.begin_write()?;
        write.set_durability(Durability::Immediate)?;
        write.set_two_phase_commit(true);
        check_project(&write, self, profile)?;
        let replayed = retained(&write, profile, &request, fp, &budget)?.is_some();
        if !replayed {
            let guards = rebase_guarded::workspace_guards(
                &prepared.plan,
                &prepared.state,
                prepared.checkpoint,
            )?;
            budget.rows(guards.len() as u64)?;
            check_guards(&write, &guards)?;
        }
        let receipt = stage_workspace(
            self,
            &write,
            &request,
            fp,
            &budget,
            &mut tree::EditBudget::default(),
        )?;
        if receipt.replayed != replayed {
            return Err(Error::Integrity("rebase skip retention changed".into()));
        }
        drop(request);
        budget.release(scratch)?;
        budget.finish()?;
        if !replayed {
            write.commit()?;
        }
        Ok(receipt)
    }
}

fn model_fingerprint(
    repository: &Repository,
    request: &CommitRequest,
    budget: &WriterBudget,
) -> Result<ContentId> {
    let scratch = request_encoder_scratch(request, repository.draft_limits())?;
    budget.reserve(scratch)?;
    let bytes =
        crate::draft::request_bytes(repository.project(), request, repository.draft_limits())?;
    let fp = ContentId::hash(&bytes);
    drop(bytes);
    budget.release(scratch)?;
    Ok(fp)
}
fn pair_limits(
    repository: &Repository,
    model: &CommitRequest,
    completion: &CommitRequest,
) -> Result<()> {
    let count = model
        .changes
        .len()
        .checked_add(completion.changes.len())
        .ok_or(Error::Limit("rebase pair changes"))?;
    if count > repository.draft_limits().max_changes {
        return Err(Error::Limit("rebase pair changes"));
    }
    let mut bytes = 0usize;
    for c in model.changes.iter().chain(&completion.changes) {
        if let Some(v) = &c.value {
            bytes = bytes
                .checked_add(v.len())
                .ok_or(Error::Limit("rebase pair bytes"))?;
        }
    }
    if bytes > repository.draft_limits().max_commit_bytes {
        return Err(Error::Limit("rebase pair bytes"));
    }
    Ok(())
}
fn read_receipt(
    read: &redb::ReadTransaction,
    profile: Profile,
    transaction: TransactionId,
    budget: &WriterBudget,
) -> Result<Option<(ContentId, ContentId)>> {
    crate::ref_namespace::ensure_model_read(read, profile, transaction)?;
    budget.fetch(0)?;
    budget.rows(1)?;
    let table = read.open_table(TRANSACTIONS)?;
    let Some(row) = table.get(transaction.as_bytes().as_slice())? else {
        return Ok(None);
    };
    let bytes = row.value();
    budget.immutable_bytes(bytes.len() as u64)?;
    if bytes.len() != 64 {
        return Err(Error::Integrity(
            "invalid rebase retained pair receipt".into(),
        ));
    }
    Ok(Some((
        ContentId::from_bytes(bytes[..32].try_into().expect("fixed receipt")),
        ContentId::from_bytes(bytes[32..].try_into().expect("fixed receipt")),
    )))
}
/// Preflight exact retained pair and full typed/model closure before acquiring a
/// native writer. A racing retention after a miss is retried, never acknowledged
/// merely because a request fingerprint happens to match.
fn retained_applied(
    repository: &Repository,
    prepared: &PreparedRebaseWorkspace<'_>,
    model: &CommitRequest,
    model_fp: ContentId,
    completion_transaction: TransactionId,
    budget: &WriterBudget,
) -> Result<Option<(ContentId, ContentId)>> {
    let read = repository.db.begin_read()?;
    let profile = crate::schema::read_profile(&read)?;
    if profile != prepared.profile {
        return Err(Error::Invalid(
            "native repository capability changed; reopening required".into(),
        ));
    }
    if read
        .open_table(META)?
        .get("project")?
        .is_none_or(|row| row.value() != repository.project().as_bytes())
    {
        return Err(Error::Integrity(
            "rebase retained preflight project mismatch".into(),
        ));
    }
    let first = read_receipt(&read, profile, model.transaction, budget)?;
    let second = read_receipt(&read, profile, completion_transaction, budget)?;
    let (Some((actual_fp, result)), Some((completion_fp, completed))) = (first, second) else {
        return if first.is_none() && second.is_none() {
            Ok(None)
        } else {
            Err(Error::TransactionReused)
        };
    };
    if actual_fp != model_fp {
        return Err(Error::TransactionReused);
    }
    let mapping = prepared.mapping(MappingOutcome::Applied {
        result_revision: result,
        model_transaction: model.transaction,
        request_commitment: model_fp,
    })?;
    let completion = rebase_request::mapping_completion_request(
        &prepared.plan,
        &prepared.state,
        prepared.checkpoint,
        prepared.decision()?,
        &mapping,
        completion_transaction,
    )?;
    pair_limits(repository, model, &completion)?;
    let fp = fingerprint(
        repository,
        &completion,
        &context(prepared, RebasePurpose::AppliedCompletion),
        budget,
    )?;
    if fp != completion_fp {
        return Err(Error::TransactionReused);
    }
    let mut audit = RebaseAudit::with_writer_budget(
        &read,
        repository.project(),
        prepared.limits.max_object_bytes,
        budget,
    )?;
    let checked = audit.audit_workspace_at(
        prepared.genesis,
        completed,
        WorkspaceRequestMode::GuardedPurpose,
    )?;
    if checked.plan != prepared.plan
        || checked.state != mapping.next_state(&prepared.plan, &prepared.state)?
    {
        return Err(Error::Integrity(
            "retained rebase pair has another typed outcome".into(),
        ));
    }
    let mut closure = prepared.limits;
    closure.max_duration = closure.max_duration.min(closure.rebase_audit.max_duration);
    crate::verification::verify_selected_revisions(
        &read,
        repository.project(),
        &checked.roots(),
        closure,
        budget.started(),
    )?;
    audit.release_workspace(checked)?;
    audit.finish_shared()?;
    Ok(Some((result, completed)))
}
impl Repository {
    /// Publish a normalized changed-only candidate and its exact guarded mapping
    /// together. This is opaque generic replay, not native dependency validation.
    pub fn apply_rebase_step(
        &self,
        prepared: &PreparedRebaseWorkspace<'_>,
        model: &CommitRequest,
        completion_transaction: TransactionId,
    ) -> Result<(Receipt, Receipt)> {
        let start = Instant::now();
        let profile = prepared.check(self)?;
        prepared.decision()?;
        if prepared.state.phase != RebasePhase::Active
            || model.branch != prepared.plan.candidate
            || model.expected_head != Some(prepared.state.mapped_tip)
        {
            return Err(Error::Invalid(
                "rebase model request has another candidate or parent".into(),
            ));
        }
        if model.transaction == completion_transaction {
            return Err(Error::TransactionReused);
        }
        let budget = prepared.writer_budget(start)?;
        let scratch = template_scratch(&prepared.plan, prepared.decision.as_ref())?;
        budget.reserve(scratch)?;
        check_values(model, prepared.limits)?;
        let model_fp = model_fingerprint(self, model, &budget)?;
        budget.rows(model.changes.len() as u64)?;
        for change in &model.changes {
            if change.value.as_ref().map(|v| Repository::blob_id(v)) == change.expected {
                return Err(Error::Invalid(
                    "rebase Applied request must contain only actual changes".into(),
                ));
            }
        }
        // Version-1 Applied mapping is315 bytes; Active/Ready STATE is171.
        // The exact combined limit is checked again against the derived request.
        let count = model
            .changes
            .len()
            .checked_add(2)
            .ok_or(Error::Limit("rebase pair changes"))?;
        let values = model.changes.iter().try_fold(315usize + 171, |n, c| {
            n.checked_add(c.value.as_ref().map_or(0, Vec::len))
                .ok_or(Error::Limit("rebase pair bytes"))
        })?;
        if count > self.draft_limits().max_changes {
            return Err(Error::Limit("rebase pair changes"));
        }
        if values > self.draft_limits().max_commit_bytes {
            return Err(Error::Limit("rebase pair bytes"));
        }
        let proof = retained_applied(
            self,
            prepared,
            model,
            model_fp,
            completion_transaction,
            &budget,
        )?;
        let write_scratch = add(
            16 << 10,
            add(
                model
                    .changes
                    .iter()
                    .filter_map(|c| c.value.as_ref())
                    .map(|v| v.len() as u64 + 4)
                    .max()
                    .unwrap_or(0),
                mul(
                    model.changes.len() as u64,
                    // Includes empty-root bulk Pending nodes, saved IDs and
                    // spines, ordering and initial rows; allocator/RSS excluded.
                    512,
                )?,
            )?,
        )?;
        budget.reserve(write_scratch)?;
        let mut write = self.db.begin_write()?;
        write.set_durability(Durability::Immediate)?;
        write.set_two_phase_commit(true);
        check_project(&write, self, profile)?;
        let stored = retained(&write, profile, model, model_fp, &budget)?;
        // No read proof exists for a retention racing this call's preflight.
        if stored.is_some() != proof.is_some() {
            return Err(Error::HeadChanged);
        }
        if let Some((result, _)) = proof
            && stored != Some(result)
        {
            return Err(Error::Integrity(
                "retained rebase model changed after proof".into(),
            ));
        }
        if proof.is_none() {
            let guards = rebase_guarded::workspace_guards(
                &prepared.plan,
                &prepared.state,
                prepared.checkpoint,
            )?;
            budget.rows(guards.len() as u64)?;
            check_guards(&write, &guards)?;
        }
        let mut shape = tree::EditBudget::default();
        let first =
            self.draft_in_transaction_budgeted(&write, model, model_fp, &mut shape, &budget)?;
        let mapping = prepared.mapping(MappingOutcome::Applied {
            result_revision: first.revision,
            model_transaction: model.transaction,
            request_commitment: model_fp,
        })?;
        let completion = rebase_request::mapping_completion_request(
            &prepared.plan,
            &prepared.state,
            prepared.checkpoint,
            prepared.decision()?,
            &mapping,
            completion_transaction,
        )?;
        pair_limits(self, model, &completion)?;
        check_values(&completion, prepared.limits)?;
        let completion_fp = fingerprint(
            self,
            &completion,
            &context(prepared, RebasePurpose::AppliedCompletion),
            &budget,
        )?;
        let completed = retained(&write, profile, &completion, completion_fp, &budget)?;
        match proof {
            Some((_, expected)) if completed != Some(expected) => {
                return Err(Error::Integrity(
                    "retained rebase completion changed after proof".into(),
                ));
            }
            None if completed.is_some() => return Err(Error::TransactionReused),
            _ => {}
        }
        let second = stage_workspace(
            self,
            &write,
            &completion,
            completion_fp,
            &budget,
            &mut shape,
        )?;
        if first.replayed != second.replayed || first.replayed != proof.is_some() {
            return Err(Error::TransactionReused);
        }
        drop(completion);
        budget.release(write_scratch)?;
        budget.release(scratch)?;
        budget.finish()?;
        if !first.replayed {
            write.commit()?;
        }
        Ok((first, second))
    }
}

#[cfg(test)]
#[path = "rebase_store_tests.rs"]
mod tests;
