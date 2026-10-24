// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded clean-saved three-way previews. Private endpoint evidence is derived
//! from a complete baseline and complete deltas, never imported summaries.
//! This is whole-record integration, not semantic validation or shared admission.
use super::owner_error;
use super::{
    Association, BaselineSummary, NativeEditSession, PendingLease, PriorRecord, RevisionEvidence,
    add,
    comparison::{ComparisonLimits, ComparisonWork},
    read_limits, validate_replacement,
};
use crate::{
    AdapterLimits, Error, NativeState, RecordKey, Result,
    delta_merge::{self, DeltaMergePlan, LogicalVersions},
    merge::{MergeAlternative, MergeKey, MergeResolution},
    reference_index::IndexChange,
    resolution::{RecordResolution, RecordResolutionChoice, validate_record_key},
};
use gitb_core::{Change, CommitRequest, ContentId, TransactionId};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    mem::size_of,
};

#[derive(Clone, Copy, Debug)]
pub struct IntegrationPreviewLimits {
    /// Shared cumulative allowances for both endpoint comparisons AND the
    /// additional logical-neighborhood probes/staging. Pending tasks are a peak.
    /// Display sampling is disabled for these internal endpoint comparisons.
    pub comparison: ComparisonLimits,
    pub max_logical_keys: usize,
    pub max_plan_bytes: usize,
    pub max_candidate_changes: usize,
    pub max_candidate_bytes: usize,
}
impl Default for IntegrationPreviewLimits {
    fn default() -> Self {
        Self {
            comparison: ComparisonLimits {
                max_staged_bytes: 32 << 20,
                max_samples: 0,
                ..Default::default()
            },
            max_logical_keys: 10_000,
            max_plan_bytes: 8 << 20,
            max_candidate_changes: 10_000,
            max_candidate_bytes: 16 << 20,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct IntegrationPreviewWork {
    pub ours: ComparisonWork,
    pub theirs: ComparisonWork,
    /// Includes both endpoint passes and repeated/absent neighborhood probes.
    pub point_reads: usize,
    pub envelope_bytes: usize,
    pub staging_bytes_charged: usize,
    pub logical_keys: usize,
}
struct LogicalRow {
    versions: LogicalVersions,
    values: [Option<StoredRow>; 3],
}
struct StoredRow {
    key: RecordKey,
    value: PriorRecord,
}
/// Opaque complete bounded plan. There is no public constructor, Clone or
/// Deserialize. Public plan/endpoint summaries cannot recreate its authority.
pub struct PreparedNativeIntegration {
    association: Association,
    _lease: PendingLease,
    base: BaselineSummary,
    base_evidence: RevisionEvidence,
    ours: BaselineSummary,
    theirs: BaselineSummary,
    theirs_evidence: RevisionEvidence,
    adapter: AdapterLimits,
    plan: DeltaMergePlan,
    rows: Vec<LogicalRow>,
    limits: IntegrationPreviewLimits,
    work: IntegrationPreviewWork,
}
impl PreparedNativeIntegration {
    pub fn plan(&self) -> &DeltaMergePlan {
        &self.plan
    }
    pub fn base(&self) -> ContentId {
        self.base.revision
    }
    pub fn ours(&self) -> ContentId {
        self.ours.revision
    }
    pub fn theirs(&self) -> ContentId {
        self.theirs.revision
    }
    pub fn work(&self) -> IntegrationPreviewWork {
        self.work
    }
}
impl std::fmt::Debug for PreparedNativeIntegration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedNativeIntegration")
            .field("base", &self.base.revision)
            .field("ours", &self.ours.revision)
            .field("theirs", &self.theirs.revision)
            .field("logical_keys", &self.rows.len())
            .finish_non_exhaustive()
    }
}
/// Exact resolved request, separately leased until dropped. This does not
/// publish a model or certify resulting core shape before the guarded writer.
pub struct PreparedIntegrationCandidate {
    _lease: PendingLease,
    request: CommitRequest,
    commitment: ContentId,
    base: ContentId,
    ours: ContentId,
    theirs: ContentId,
    plan: ContentId,
    charged_bytes: usize,
}
impl PreparedIntegrationCandidate {
    /// Internal consuming transfer retains the original shared-ledger lease.
    pub(crate) fn into_request_parts(self) -> (CommitRequest, PendingLease) {
        (self.request, self._lease)
    }
    pub fn request(&self) -> &CommitRequest {
        &self.request
    }
    pub fn commitment(&self) -> ContentId {
        self.commitment
    }
    pub fn base(&self) -> ContentId {
        self.base
    }
    pub fn ours(&self) -> ContentId {
        self.ours
    }
    pub fn theirs(&self) -> ContentId {
        self.theirs
    }
    pub fn plan_id(&self) -> ContentId {
        self.plan
    }
    /// Cumulative request-copy and conservative canonical-encoding charges.
    pub fn staging_bytes_charged(&self) -> usize {
        self.charged_bytes
    }
}
/// Changed-only rebase result. Empty carries its own reservation and is not a
/// synthetic model request; only the guarded rebase wrapper may turn it into Skip.
// Keep this bounded private result on the stack: boxing Changed would introduce
// a heap allocation on every existing public integration candidate path too.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RebaseIntegrationCandidate {
    Empty(PreparedEmptyIntegration),
    Changed(PreparedIntegrationCandidate),
}
/// Private evidence that the complete selected overlay equals ours. The lease
/// remains live across the caller's guarded completion, just as for Changed.
pub(crate) struct PreparedEmptyIntegration {
    _lease: PendingLease,
}
/// Prechecked private endpoint transfer. The mutable borrow excludes cursor
/// mutation before acknowledgment; dropping the token leaves the baseline alone.
/// This is separate from public selected-head comparison adoption.
pub(crate) struct PreparedIntegrationAdvance<'session, 'repo> {
    session: &'session mut NativeEditSession<'repo>,
    next: BaselineSummary,
    evidence: RevisionEvidence,
}
impl PreparedIntegrationAdvance<'_, '_> {
    /// Call only after the intended guarded rebase step has completed. All
    /// association, baseline and health checks happened before the writer call.
    /// No I/O, allocation, decoding or fallible validation follows its ACK here.
    pub(crate) fn acknowledge(self) {
        self.session.current = self.next;
        self.session.evidence = self.evidence;
    }
    /// A caller observing an uncertain core outcome may retire the cached proof
    /// without performing any post-outcome I/O or reporting a false rollback.
    pub(crate) fn retire(self) {
        self.session.retire_rebase();
    }
}

impl std::fmt::Debug for PreparedIntegrationCandidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedIntegrationCandidate")
            .field("commitment", &self.commitment)
            .field("changes", &self.request.changes.len())
            .finish_non_exhaustive()
    }
}

struct Budget {
    limits: IntegrationPreviewLimits,
    work: IntegrationPreviewWork,
}
impl Budget {
    fn stage(&mut self, bytes: usize) -> Result<()> {
        let next = add(
            self.work.staging_bytes_charged,
            bytes,
            "integration staging bytes",
        )?;
        if next > self.limits.comparison.max_staged_bytes {
            return Err(Error::Limit("integration staging bytes"));
        }
        self.work.staging_bytes_charged = next;
        Ok(())
    }
    fn probe(
        &mut self,
        session: &NativeEditSession<'_>,
        revision: ContentId,
        key: &RecordKey,
    ) -> Result<Option<StoredRow>> {
        if self.work.point_reads >= self.limits.comparison.max_point_reads {
            return Err(Error::Limit("integration point reads"));
        }
        self.stage(add(
            size_of::<StoredRow>(),
            key.key_len(),
            "integration key bytes",
        )?)?;
        self.work.point_reads += 1;
        let remaining = self
            .limits
            .comparison
            .max_envelope_bytes
            .saturating_sub(self.work.envelope_bytes);
        let staging = self
            .limits
            .comparison
            .max_staged_bytes
            .saturating_sub(self.work.staging_bytes_charged);
        let cap = read_limits(session.limits.adapter)?
            .max_value_bytes
            .min(remaining)
            .min(staging);
        let Some(value) = session.read_prior(revision, key, cap)? else {
            return Ok(None);
        };
        self.stage(value.envelope.len())?;
        self.work.envelope_bytes = add(
            self.work.envelope_bytes,
            value.envelope.len(),
            "integration envelope bytes",
        )?;
        validate_replacement(key, Some(value.raw()), session.limits.adapter)?;
        Ok(Some(StoredRow {
            key: key.clone(),
            value,
        }))
    }
    fn logical(
        &mut self,
        session: &NativeEditSession<'_>,
        revision: ContentId,
        key: &MergeKey,
    ) -> Result<Option<StoredRow>> {
        match key {
            MergeKey::Record(key) => self.probe(session, revision, key),
            MergeKey::Element(id) => {
                let mut row = None;
                for key in [
                    RecordKey::Element(*id),
                    RecordKey::Type(*id),
                    RecordKey::View(*id),
                ] {
                    if let Some(value) = self.probe(session, revision, &key)? {
                        if row.is_some() {
                            return Err(Error::Invalid("duplicate integration native identity"));
                        }
                        row = Some(value);
                    }
                }
                Ok(row)
            }
        }
    }
}
fn merge_key(key: &RecordKey) -> MergeKey {
    match key {
        RecordKey::Element(id) | RecordKey::Type(id) | RecordKey::View(id) => {
            MergeKey::Element(*id)
        }
        _ => MergeKey::Record(key.clone()),
    }
}
fn alternative(row: &Option<StoredRow>) -> Option<MergeAlternative> {
    row.as_ref().map(|row| MergeAlternative {
        key: row.key.clone(),
        content: ContentId::hash(row.value.raw()),
    })
}
fn remaining(mut limits: ComparisonLimits, used: ComparisonWork) -> Result<ComparisonLimits> {
    limits.core.max_node_reads = limits
        .core
        .max_node_reads
        .checked_sub(used.core.nodes_read)
        .ok_or(Error::Limit("integration node reads"))?;
    limits.core.max_read_bytes = limits
        .core
        .max_read_bytes
        .checked_sub(used.core.node_bytes)
        .ok_or(Error::Limit("integration node bytes"))?;
    limits.core.max_changes = limits
        .core
        .max_changes
        .checked_sub(used.core.changes)
        .ok_or(Error::Limit("integration structural changes"))?;
    limits.core.max_work = limits
        .core
        .max_work
        .checked_sub(used.core.work)
        .ok_or(Error::Limit("integration structural work"))?;
    // Both passes are sequential; max_pending_work remains the same peak bound.
    limits.max_point_reads = limits
        .max_point_reads
        .checked_sub(used.point_reads)
        .ok_or(Error::Limit("integration point reads"))?;
    limits.max_envelope_bytes = limits
        .max_envelope_bytes
        .checked_sub(used.envelope_bytes)
        .ok_or(Error::Limit("integration envelope bytes"))?;
    limits.max_staged_bytes = limits
        .max_staged_bytes
        .checked_sub(used.staging_bytes_charged)
        .ok_or(Error::Limit("integration staging bytes"))?;
    limits.max_touched_ids = limits
        .max_touched_ids
        .checked_sub(used.touched_ids)
        .ok_or(Error::Limit("integration touched identities"))?;
    limits.max_samples = 0;
    Ok(limits)
}
fn logical_key_bytes(key: &MergeKey) -> usize {
    match key {
        MergeKey::Element(_) => 8,
        MergeKey::Record(key) => key.key_len(),
    }
}
struct CountJson {
    bytes: usize,
    max: usize,
}
impl io::Write for CountJson {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let next = self
            .bytes
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::other("plan byte overflow"))?;
        if next > self.max {
            return Err(io::Error::other("plan byte limit"));
        }
        self.bytes = next;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn plan_size(plan: &DeltaMergePlan, max: usize) -> Result<usize> {
    let mut writer = CountJson { bytes: 0, max };
    serde_json::to_writer(&mut writer, plan).map_err(|_| Error::Limit("integration plan bytes"))?;
    Ok(writer.bytes)
}

impl NativeEditSession<'_> {
    /// Derive an exact-base whole-record preview without adopting either side.
    /// The two endpoint passes and neighborhoods share cumulative allowances;
    /// no complete target snapshot is materialized or hidden fallback used.
    pub fn prepare_integration(
        &self,
        ours: ContentId,
        theirs: ContentId,
        limits: IntegrationPreviewLimits,
    ) -> Result<PreparedNativeIntegration> {
        self.ready()?;
        if !self.evidence.clean.is_clean() {
            return Err(Error::Invalid("integration requires clean saved snapshots"));
        }
        let reservation = add(
            size_of::<PreparedNativeIntegration>(),
            limits.comparison.max_staged_bytes,
            "integration pending bytes",
        )?;
        let lease = self.owner.reserve(reservation).map_err(owner_error)?;
        let endpoint_limits = ComparisonLimits {
            max_samples: 0,
            ..limits.comparison
        };
        let left =
            self.prepare_comparison_inner(ours, NativeState::Saved, endpoint_limits, None)?;
        if !left.target_evidence.clean.is_clean() {
            return Err(Error::Invalid("integration requires clean saved snapshots"));
        }
        let right = self.prepare_comparison_inner(
            theirs,
            NativeState::Saved,
            remaining(endpoint_limits, left.work())?,
            None,
        )?;
        if !right.target_evidence.clean.is_clean() {
            return Err(Error::Invalid("integration requires clean saved snapshots"));
        }
        let left_work = left.work();
        let right_work = right.work();
        let mut budget = Budget {
            limits,
            work: IntegrationPreviewWork {
                ours: left_work,
                theirs: right_work,
                point_reads: add(
                    left_work.point_reads,
                    right_work.point_reads,
                    "integration point reads",
                )?,
                envelope_bytes: add(
                    left_work.envelope_bytes,
                    right_work.envelope_bytes,
                    "integration envelope bytes",
                )?,
                staging_bytes_charged: add(
                    left_work.staging_bytes_charged,
                    right_work.staging_bytes_charged,
                    "integration staging bytes",
                )?,
                logical_keys: 0,
            },
        };
        let mut keys = BTreeSet::new();
        for event in left.raw_events().iter().chain(right.raw_events()) {
            let bytes = event.key.key_len();
            // Charge a candidate key before cloning, including duplicate probes.
            budget.stage(add(size_of::<MergeKey>(), bytes, "integration key bytes")?)?;
            let key = merge_key(&event.key);
            if !keys.contains(&key) && keys.len() >= limits.max_logical_keys {
                return Err(Error::Limit("integration logical keys"));
            }
            keys.insert(key);
        }
        let mut rows = Vec::new();
        let mut versions = Vec::new();
        for key in keys {
            budget.stage(add(
                size_of::<LogicalRow>() + size_of::<LogicalVersions>(),
                logical_key_bytes(&key),
                "integration logical bytes",
            )?)?;
            let values = [
                budget.logical(self, self.current.revision, &key)?,
                budget.logical(self, ours, &key)?,
                budget.logical(self, theirs, &key)?,
            ];
            // Reserve cloned summary keys/alternatives and a possible conflict
            // BEFORE the classifier can allocate its canonical summary.
            let clone_bytes = values.iter().flatten().try_fold(0usize, |total, row| {
                add(total, row.key.key_len(), "integration alternative bytes")
            })?;
            budget.stage(add(
                1024,
                clone_bytes
                    .checked_mul(3)
                    .ok_or(Error::Limit("integration alternative bytes"))?,
                "integration alternative bytes",
            )?)?;
            let row = LogicalVersions {
                key,
                base: alternative(&values[0]),
                ours: alternative(&values[1]),
                theirs: alternative(&values[2]),
            };
            versions.push(row.clone());
            rows.push(LogicalRow {
                versions: row,
                values,
            });
        }
        let plan = delta_merge::plan(
            self.current.project,
            self.current.revision,
            ours,
            theirs,
            &versions,
        )?;
        budget.stage(plan_size(&plan, limits.max_plan_bytes)?)?;
        budget.work.logical_keys = rows.len();
        self.ready()?;
        Ok(PreparedNativeIntegration {
            association: self.owner.association(),
            _lease: lease,
            base: self.current,
            base_evidence: self.evidence,
            ours: left.target(),
            theirs: right.target(),
            theirs_evidence: right.target_evidence,
            adapter: self.limits.adapter,
            plan,
            rows,
            limits,
            work: budget.work,
        })
    }
    pub fn prepare_integration_candidate(
        &self,
        preview: &PreparedNativeIntegration,
        resolutions: &[MergeResolution],
        transaction: TransactionId,
        message: &str,
    ) -> Result<PreparedIntegrationCandidate> {
        preview.prepare_candidate(self, resolutions, transaction, message)
    }
}

impl PreparedNativeIntegration {
    pub fn prepare_candidate(
        &self,
        session: &NativeEditSession<'_>,
        resolutions: &[MergeResolution],
        transaction: TransactionId,
        message: &str,
    ) -> Result<PreparedIntegrationCandidate> {
        match self.prepare_candidate_inner(session, resolutions, transaction, message, true)? {
            RebaseIntegrationCandidate::Changed(candidate) => Ok(candidate),
            RebaseIntegrationCandidate::Empty(_) => {
                Err(Error::Invalid("integration requires a model revision"))
            }
        }
    }
    /// Preserve the actual changed-only delta for guarded native-record replay.
    /// An empty overlay does not mint a no-op manifest write or Applied request.
    pub(crate) fn prepare_rebase_candidate(
        &self,
        session: &NativeEditSession<'_>,
        resolutions: &[MergeResolution],
        transaction: TransactionId,
        message: &str,
    ) -> Result<RebaseIntegrationCandidate> {
        self.prepare_candidate_inner(session, resolutions, transaction, message, false)
    }
    /// Observe only the actual mapped/ours-to-result native delta, after all
    /// candidate validation. The caller reserves the full index allowance and
    /// max_candidate_changes * size_of::<IndexChange>() before invoking this
    /// private path. Borrowed metadata lives only through the callback.
    pub(crate) fn prepare_rebase_candidate_observed<T>(
        &self,
        session: &NativeEditSession<'_>,
        resolutions: &[MergeResolution],
        transaction: TransactionId,
        message: &str,
        observe: impl FnOnce(&[IndexChange<'_>]) -> Result<T>,
    ) -> Result<(RebaseIntegrationCandidate, T)> {
        self.prepare_candidate_inner_observed(
            session,
            resolutions,
            transaction,
            message,
            CandidateMode {
                retain_empty_revision: false,
                observe_delta: true,
            },
            observe,
        )
    }
    /// Bind the exact validated original endpoint before the core completion.
    /// Historical retries must use their own matching temporary session rather
    /// than moving a newer reusable cursor backwards.
    pub(crate) fn prepare_rebase_advance<'session, 'repo>(
        &self,
        session: &'session mut NativeEditSession<'repo>,
    ) -> Result<PreparedIntegrationAdvance<'session, 'repo>> {
        session.ready()?;
        if !self.association.same_as(&session.owner.association()) {
            return Err(Error::Invalid(
                "integration belongs to another native session",
            ));
        }
        if self.base != session.current || self.base_evidence != session.evidence {
            return Err(gitb_core::Error::HeadChanged.into());
        }
        Ok(PreparedIntegrationAdvance {
            session,
            next: self.theirs,
            evidence: self.theirs_evidence,
        })
    }
    fn prepare_candidate_inner(
        &self,
        session: &NativeEditSession<'_>,
        resolutions: &[MergeResolution],
        transaction: TransactionId,
        message: &str,
        retain_empty_revision: bool,
    ) -> Result<RebaseIntegrationCandidate> {
        self.prepare_candidate_inner_observed(
            session,
            resolutions,
            transaction,
            message,
            CandidateMode {
                retain_empty_revision,
                observe_delta: false,
            },
            |_| Ok(()),
        )
        .map(|(candidate, ())| candidate)
    }
    fn prepare_candidate_inner_observed<T>(
        &self,
        session: &NativeEditSession<'_>,
        resolutions: &[MergeResolution],
        transaction: TransactionId,
        message: &str,
        mode: CandidateMode,
        observe: impl FnOnce(&[IndexChange<'_>]) -> Result<T>,
    ) -> Result<(RebaseIntegrationCandidate, T)> {
        session.ready()?;
        if !self.association.same_as(&session.owner.association()) {
            return Err(Error::Invalid(
                "integration belongs to another native session",
            ));
        }
        if self.base != session.current || self.base_evidence != session.evidence {
            return Err(gitb_core::Error::HeadChanged.into());
        }
        if resolutions.len() > self.plan.conflicts.len() {
            return Err(Error::Invalid("extra integration resolutions"));
        }
        if message.len() > session.core_limits.max_message_bytes {
            return Err(Error::Limit("integration candidate message"));
        }
        let mut used = add(
            size_of::<CommitRequest>(),
            add(
                session.owner.branch().len(),
                message.len(),
                "integration candidate bytes",
            )?,
            "integration candidate bytes",
        )?;
        // Precharge the classifier's complete conflict-ID set, its supplied-ID
        // duplicate set and our choice map BEFORE any of those allocations.
        // Logical entries exclude allocator/tree-node overhead and are not RSS.
        let all_ids = self
            .plan
            .conflicts
            .len()
            .checked_mul(size_of::<ContentId>())
            .ok_or(Error::Limit("integration resolution metadata"))?;
        let choice_width = size_of::<ContentId>() * 2 + size_of::<crate::merge::ResolutionChoice>();
        let supplied_ids = resolutions
            .len()
            .checked_mul(choice_width)
            .ok_or(Error::Limit("integration resolution metadata"))?;
        used = add(
            used,
            add(all_ids, supplied_ids, "integration resolution metadata")?,
            "integration candidate bytes",
        )?;
        if used > self.limits.max_candidate_bytes {
            return Err(Error::Limit("integration candidate bytes"));
        }
        let reservation = add(
            size_of::<PreparedIntegrationCandidate>(),
            self.limits.max_candidate_bytes,
            "integration candidate pending bytes",
        )?;
        let lease = session.owner.reserve(reservation).map_err(owner_error)?;
        delta_merge::validate_resolutions(&self.plan, resolutions)?;
        let choices: BTreeMap<_, _> = resolutions
            .iter()
            .map(|resolution| (resolution.conflict, resolution.choice))
            .collect();
        let mut conflicts = self.plan.conflicts.iter().peekable();
        let mut changes = Vec::new();
        let mut observed = mode.observe_delta.then(Vec::new);
        let mut counts = self.ours;
        for row in &self.rows {
            let choice = if conflicts
                .peek()
                .is_some_and(|conflict| conflict.key == row.versions.key)
            {
                let conflict = conflicts.next().expect("peeked conflict");
                choices.get(&conflict.id).copied()
            } else {
                None
            };
            let selected = delta_merge::selected(&row.versions, choice)?;
            if selected == row.versions.ours.as_ref() {
                continue;
            }
            let chosen = selected
                .map(|alternative| {
                    let alternatives =
                        [&row.versions.base, &row.versions.ours, &row.versions.theirs];
                    alternatives
                        .iter()
                        .zip(&row.values)
                        .find_map(|(summary, value)| {
                            (summary.as_ref() == Some(alternative))
                                .then_some(value.as_ref())
                                .flatten()
                        })
                        .ok_or(Error::Invalid("integration selected alternative missing"))
                })
                .transpose()?;
            let old = row.values[1].as_ref();
            if let Some(old) = old {
                counts.records = counts
                    .records
                    .checked_sub(1)
                    .ok_or(Error::Invalid("integration candidate count underflow"))?;
                counts.bytes = counts
                    .bytes
                    .checked_sub(add(
                        old.key.key_len(),
                        old.value.raw().len(),
                        "integration candidate raw bytes",
                    )?)
                    .ok_or(Error::Invalid("integration candidate byte underflow"))?;
                if chosen.is_none_or(|selected| selected.key != old.key) {
                    validate_replacement(&old.key, None, session.limits.adapter)?;
                    push_change(
                        &mut changes,
                        &mut used,
                        self.limits,
                        session.core_limits.max_changes,
                        Change {
                            element: super::super::encoded(&old.key, &[])?.0,
                            expected: Some(old.value.commitment),
                            value: None,
                        },
                    )?;
                    observe_change(
                        &mut observed,
                        self.limits.max_candidate_changes,
                        &old.key,
                        None,
                    )?;
                }
            }
            if let Some(chosen) = chosen {
                validate_replacement(
                    &chosen.key,
                    Some(chosen.value.raw()),
                    session.limits.adapter,
                )?;
                counts.records = add(counts.records, 1, "integration candidate records")?;
                counts.bytes = add(
                    counts.bytes,
                    add(
                        chosen.key.key_len(),
                        chosen.value.raw().len(),
                        "integration candidate raw bytes",
                    )?,
                    "integration candidate raw bytes",
                )?;
                counts.max_key_bytes_upper_bound =
                    counts.max_key_bytes_upper_bound.max(chosen.key.key_len());
                counts.max_record_bytes_upper_bound = counts
                    .max_record_bytes_upper_bound
                    .max(chosen.value.raw().len());
                let expected = old
                    .filter(|old| old.key == chosen.key)
                    .map(|old| old.value.commitment);
                preflight_change(
                    changes.len(),
                    used,
                    chosen.value.envelope.len(),
                    self.limits,
                    session.core_limits.max_changes,
                )?;
                push_change(
                    &mut changes,
                    &mut used,
                    self.limits,
                    session.core_limits.max_changes,
                    Change {
                        element: super::super::encoded(&chosen.key, &[])?.0,
                        expected,
                        value: Some(chosen.value.envelope.clone()),
                    },
                )?;
                observe_change(
                    &mut observed,
                    self.limits.max_candidate_changes,
                    &chosen.key,
                    Some(chosen.value.raw()),
                )?;
            }
        }
        if counts.records > session.limits.adapter.max_records
            || counts.bytes > session.limits.adapter.max_total_bytes
        {
            return Err(Error::Limit("integration candidate native totals"));
        }
        if changes.is_empty() && !mode.retain_empty_revision {
            session.ready()?;
            let observation = observe(&[])?;
            return Ok((
                RebaseIntegrationCandidate::Empty(PreparedEmptyIntegration { _lease: lease }),
                observation,
            ));
        }
        // An unchanged resolved model still gets a genuine integration revision,
        // using the exact unchanged project-bound manifest as a nonempty request.
        if changes.is_empty() {
            let value = super::super::manifest(self.base.project);
            preflight_change(
                0,
                used,
                value.len(),
                self.limits,
                session.core_limits.max_changes,
            )?;
            push_change(
                &mut changes,
                &mut used,
                self.limits,
                session.core_limits.max_changes,
                Change {
                    element: super::super::manifest_id(),
                    expected: Some(gitb_core::Repository::blob_id(&value)),
                    value: Some(value),
                },
            )?;
        }
        changes.sort_unstable_by_key(|change| change.element);
        if changes
            .windows(2)
            .any(|pair| pair[0].element == pair[1].element)
        {
            return Err(Error::Invalid("integration candidate projection collision"));
        }
        let request = CommitRequest {
            branch: session.owner.branch().to_owned(),
            transaction,
            expected_head: Some(self.ours.revision),
            message: message.into(),
            changes,
        };
        // Charge the additional temporary canonical request buffer BEFORE the
        // core encoder allocates/copies it. Optional expected values use a
        // conservative present encoding; the bound is independent of quotas.
        used = add(
            used,
            request_encoding_bound(&request)?,
            "integration candidate bytes",
        )?;
        if used > self.limits.max_candidate_bytes {
            return Err(Error::Limit("integration candidate bytes"));
        }
        let bytes =
            gitb_core::draft::request_bytes(self.base.project, &request, session.core_limits)?;
        let mut hash = Sha256::new();
        hash.update(b"gitb/bimopen-integration-candidate-request/v2\0");
        hash.update(self.base.project.as_bytes());
        hash.update(self.plan.id.as_bytes());
        hash.update(self.ours.revision.as_bytes());
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
        let commitment = ContentId::from_bytes(hash.finalize().into());
        session.ready()?;
        let observation = observe(observed.as_deref().unwrap_or_default())?;
        Ok((
            RebaseIntegrationCandidate::Changed(PreparedIntegrationCandidate {
                _lease: lease,
                request,
                commitment,
                base: self.base.revision,
                ours: self.ours.revision,
                theirs: self.theirs.revision,
                plan: self.plan.id,
                charged_bytes: used,
            }),
            observation,
        ))
    }
    /// Validate a partial owned-resolution set before a durable decision is
    /// recorded. This checks native framing and exact logical placement only;
    /// it does not certify references, geometry or combined overlay validity.
    /// The internal caller must retain the shared-session reservation covering
    /// this temporary validation metadata; this is not a public proof API.
    pub(crate) fn validate_record_resolutions(
        &self,
        resolutions: &[RecordResolution],
    ) -> Result<()> {
        if self.plan.profile != delta_merge::DELTA_MERGE_PROFILE || self.plan.semantically_validated
        {
            return Err(Error::Invalid("unsupported integration plan profile"));
        }
        if resolutions.len() > self.plan.conflicts.len() {
            return Err(Error::Invalid("extra integration resolutions"));
        }
        let metadata = self
            .plan
            .conflicts
            .len()
            .checked_mul(size_of::<ContentId>() * 2)
            .and_then(|n| {
                resolutions
                    .len()
                    .checked_mul(size_of::<ContentId>())
                    .and_then(|m| n.checked_add(m))
            })
            .ok_or(Error::Limit("integration resolution metadata"))?;
        if add(
            metadata,
            self.record_resolution_bytes(resolutions)?,
            "integration candidate bytes",
        )? > self.limits.max_candidate_bytes
        {
            return Err(Error::Limit("integration candidate bytes"));
        }
        let conflicts: BTreeMap<_, _> = self.plan.conflicts.iter().map(|c| (c.id, c)).collect();
        if conflicts.len() != self.plan.conflicts.len() {
            return Err(Error::Invalid("duplicate integration conflict identity"));
        }
        let mut seen = BTreeSet::new();
        for resolution in resolutions {
            let conflict = conflicts
                .get(&resolution.conflict)
                .ok_or(Error::Invalid("unknown integration resolution"))?;
            if !seen.insert(resolution.conflict) {
                return Err(Error::Invalid("duplicate integration resolution"));
            }
            if let RecordResolutionChoice::Edited { key, raw } = &resolution.choice {
                validate_record_key(&conflict.key, key)?;
                validate_replacement(key, Some(raw), self.adapter)?;
                if matches!(key, RecordKey::Journal(_))
                    || matches!(key, RecordKey::Meta(name) if name == "journal_header")
                {
                    return Err(Error::Invalid("integration requires clean saved snapshots"));
                }
            }
        }
        Ok(())
    }
    fn record_resolution_bytes(&self, resolutions: &[RecordResolution]) -> Result<usize> {
        // Cheap complete raw/count pass before any resolution map, parse,
        // copied envelope or canonical serializer can allocate.
        resolutions.iter().try_fold(0usize, |used, resolution| {
            let extra = match &resolution.choice {
                RecordResolutionChoice::Edited { key, raw } => add(
                    add(
                        raw.len(),
                        key.key_len()
                            .checked_mul(4)
                            .ok_or(Error::Limit("integration resolution bytes"))?,
                        "integration resolution bytes",
                    )?,
                    64,
                    "integration resolution bytes",
                )?,
                _ => 0,
            };
            add(used, extra, "integration resolution bytes")
        })
    }
    /// Resolve conflicts with borrowed caller-owned whole-record alternatives.
    /// The returned request owns exact projected bytes under the shared lease.
    pub fn prepare_record_candidate(
        &self,
        session: &NativeEditSession<'_>,
        resolutions: &[RecordResolution],
        transaction: TransactionId,
        message: &str,
    ) -> Result<PreparedIntegrationCandidate> {
        match self.prepare_record_candidate_inner(
            session,
            resolutions,
            transaction,
            message,
            true,
        )? {
            RebaseIntegrationCandidate::Changed(candidate) => Ok(candidate),
            RebaseIntegrationCandidate::Empty(_) => {
                Err(Error::Invalid("integration requires a model revision"))
            }
        }
    }
    /// Changed-only owned alternative path. Equality to ours is genuine Empty;
    /// the guarded rebase caller, rather than a fake manifest write, selects Skip.
    pub(crate) fn prepare_edited_rebase_candidate(
        &self,
        session: &NativeEditSession<'_>,
        resolutions: &[RecordResolution],
        transaction: TransactionId,
        message: &str,
    ) -> Result<RebaseIntegrationCandidate> {
        self.prepare_record_candidate_inner(session, resolutions, transaction, message, false)
    }
    /// Observe only the actual mapped/ours-to-result native delta, after all
    /// candidate validation. The caller reserves the full index allowance and
    /// max_candidate_changes * size_of::<IndexChange>() before invoking this
    /// private path. Borrowed metadata lives only through the callback.
    pub(crate) fn prepare_edited_rebase_candidate_observed<T>(
        &self,
        session: &NativeEditSession<'_>,
        resolutions: &[RecordResolution],
        transaction: TransactionId,
        message: &str,
        observe: impl FnOnce(&[IndexChange<'_>]) -> Result<T>,
    ) -> Result<(RebaseIntegrationCandidate, T)> {
        self.prepare_record_candidate_inner_observed(
            session,
            resolutions,
            transaction,
            message,
            CandidateMode {
                retain_empty_revision: false,
                observe_delta: true,
            },
            observe,
        )
    }
    fn prepare_record_candidate_inner(
        &self,
        session: &NativeEditSession<'_>,
        resolutions: &[RecordResolution],
        transaction: TransactionId,
        message: &str,
        retain_empty_revision: bool,
    ) -> Result<RebaseIntegrationCandidate> {
        self.prepare_record_candidate_inner_observed(
            session,
            resolutions,
            transaction,
            message,
            CandidateMode {
                retain_empty_revision,
                observe_delta: false,
            },
            |_| Ok(()),
        )
        .map(|(candidate, ())| candidate)
    }
    fn prepare_record_candidate_inner_observed<T>(
        &self,
        session: &NativeEditSession<'_>,
        resolutions: &[RecordResolution],
        transaction: TransactionId,
        message: &str,
        mode: CandidateMode,
        observe: impl FnOnce(&[IndexChange<'_>]) -> Result<T>,
    ) -> Result<(RebaseIntegrationCandidate, T)> {
        session.ready()?;
        if !self.association.same_as(&session.owner.association()) {
            return Err(Error::Invalid(
                "integration belongs to another native session",
            ));
        }
        if self.base != session.current || self.base_evidence != session.evidence {
            return Err(gitb_core::Error::HeadChanged.into());
        }
        if resolutions.len() > self.plan.conflicts.len() {
            return Err(Error::Invalid("extra integration resolutions"));
        }
        if message.len() > session.core_limits.max_message_bytes {
            return Err(Error::Limit("integration candidate message"));
        }
        let mut used = add(
            size_of::<CommitRequest>(),
            add(
                session.owner.branch().len(),
                message.len(),
                "integration candidate bytes",
            )?,
            "integration candidate bytes",
        )?;
        // Precharge the classifier's complete conflict-ID set, its supplied-ID
        // duplicate set and our choice map BEFORE any of those allocations.
        // Logical entries exclude allocator/tree-node overhead and are not RSS.
        let all_ids = self
            .plan
            .conflicts
            .len()
            .checked_mul(size_of::<ContentId>() * 2)
            .ok_or(Error::Limit("integration resolution metadata"))?;
        let choice_width = size_of::<ContentId>() * 2 + size_of::<RecordResolutionChoice>();
        let supplied_ids = resolutions
            .len()
            .checked_mul(choice_width)
            .ok_or(Error::Limit("integration resolution metadata"))?;
        used = add(
            used,
            add(all_ids, supplied_ids, "integration resolution metadata")?,
            "integration candidate bytes",
        )?;
        used = add(
            used,
            self.record_resolution_bytes(resolutions)?,
            "integration candidate bytes",
        )?;
        if used > self.limits.max_candidate_bytes {
            return Err(Error::Limit("integration candidate bytes"));
        }
        let reservation = add(
            size_of::<PreparedIntegrationCandidate>(),
            self.limits.max_candidate_bytes,
            "integration candidate pending bytes",
        )?;
        let lease = session.owner.reserve(reservation).map_err(owner_error)?;
        self.validate_record_resolutions(resolutions)?;
        let choices: BTreeMap<_, _> = resolutions
            .iter()
            .map(|resolution| (resolution.conflict, &resolution.choice))
            .collect();
        let mut conflicts = self.plan.conflicts.iter().peekable();
        let mut changes = Vec::new();
        let mut observed = mode.observe_delta.then(Vec::new);
        let mut counts = self.ours;
        for row in &self.rows {
            let choice = if conflicts
                .peek()
                .is_some_and(|conflict| conflict.key == row.versions.key)
            {
                let conflict = conflicts.next().expect("peeked conflict");
                choices.get(&conflict.id).copied()
            } else {
                None
            };
            let chosen = selected_record(row, choice)?;
            if match (chosen.as_ref(), row.values[1].as_ref()) {
                (None, None) => true,
                (Some(selected), Some(old)) => {
                    selected.key() == &old.key && selected.raw() == old.value.raw()
                }
                _ => false,
            } {
                continue;
            }
            let old = row.values[1].as_ref();
            if let Some(old) = old {
                counts.records = counts
                    .records
                    .checked_sub(1)
                    .ok_or(Error::Invalid("integration candidate count underflow"))?;
                counts.bytes = counts
                    .bytes
                    .checked_sub(add(
                        old.key.key_len(),
                        old.value.raw().len(),
                        "integration candidate raw bytes",
                    )?)
                    .ok_or(Error::Invalid("integration candidate byte underflow"))?;
                if chosen
                    .as_ref()
                    .is_none_or(|selected| selected.key() != &old.key)
                {
                    validate_replacement(&old.key, None, session.limits.adapter)?;
                    push_change(
                        &mut changes,
                        &mut used,
                        self.limits,
                        session.core_limits.max_changes,
                        Change {
                            element: super::super::encoded(&old.key, &[])?.0,
                            expected: Some(old.value.commitment),
                            value: None,
                        },
                    )?;
                    observe_change(
                        &mut observed,
                        self.limits.max_candidate_changes,
                        &old.key,
                        None,
                    )?;
                }
            }
            if let Some(chosen) = chosen {
                validate_replacement(chosen.key(), Some(chosen.raw()), session.limits.adapter)?;
                counts.records = add(counts.records, 1, "integration candidate records")?;
                counts.bytes = add(
                    counts.bytes,
                    add(
                        chosen.key().key_len(),
                        chosen.raw().len(),
                        "integration candidate raw bytes",
                    )?,
                    "integration candidate raw bytes",
                )?;
                counts.max_key_bytes_upper_bound =
                    counts.max_key_bytes_upper_bound.max(chosen.key().key_len());
                counts.max_record_bytes_upper_bound =
                    counts.max_record_bytes_upper_bound.max(chosen.raw().len());
                let expected = old
                    .filter(|old| old.key == *chosen.key())
                    .map(|old| old.value.commitment);
                preflight_change(
                    changes.len(),
                    used,
                    chosen.envelope_len()?,
                    self.limits,
                    session.core_limits.max_changes,
                )?;
                push_change(
                    &mut changes,
                    &mut used,
                    self.limits,
                    session.core_limits.max_changes,
                    Change {
                        element: super::super::encoded(chosen.key(), &[])?.0,
                        expected,
                        value: Some(chosen.envelope()?),
                    },
                )?;
                observe_change(
                    &mut observed,
                    self.limits.max_candidate_changes,
                    chosen.key(),
                    Some(chosen.raw()),
                )?;
            }
        }
        if counts.records > session.limits.adapter.max_records
            || counts.bytes > session.limits.adapter.max_total_bytes
        {
            return Err(Error::Limit("integration candidate native totals"));
        }
        if changes.is_empty() && !mode.retain_empty_revision {
            session.ready()?;
            let observation = observe(&[])?;
            return Ok((
                RebaseIntegrationCandidate::Empty(PreparedEmptyIntegration { _lease: lease }),
                observation,
            ));
        }
        // An unchanged resolved model still gets a genuine integration revision,
        // using the exact unchanged project-bound manifest as a nonempty request.
        if changes.is_empty() {
            let value = super::super::manifest(self.base.project);
            preflight_change(
                0,
                used,
                value.len(),
                self.limits,
                session.core_limits.max_changes,
            )?;
            push_change(
                &mut changes,
                &mut used,
                self.limits,
                session.core_limits.max_changes,
                Change {
                    element: super::super::manifest_id(),
                    expected: Some(gitb_core::Repository::blob_id(&value)),
                    value: Some(value),
                },
            )?;
        }
        changes.sort_unstable_by_key(|change| change.element);
        if changes
            .windows(2)
            .any(|pair| pair[0].element == pair[1].element)
        {
            return Err(Error::Invalid("integration candidate projection collision"));
        }
        let request = CommitRequest {
            branch: session.owner.branch().to_owned(),
            transaction,
            expected_head: Some(self.ours.revision),
            message: message.into(),
            changes,
        };
        // Charge the additional temporary canonical request buffer BEFORE the
        // core encoder allocates/copies it. Optional expected values use a
        // conservative present encoding; the bound is independent of quotas.
        used = add(
            used,
            request_encoding_bound(&request)?,
            "integration candidate bytes",
        )?;
        if used > self.limits.max_candidate_bytes {
            return Err(Error::Limit("integration candidate bytes"));
        }
        let bytes =
            gitb_core::draft::request_bytes(self.base.project, &request, session.core_limits)?;
        let mut hash = Sha256::new();
        hash.update(b"gitb/bimopen-record-candidate-request/v4\0");
        hash.update(self.base.project.as_bytes());
        hash.update(self.plan.id.as_bytes());
        hash.update(self.ours.revision.as_bytes());
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
        // Exact sorted owned alternatives remain bound even if two choices
        // happen to produce the same candidate request. This is streamed and
        // does not allocate a second JSON payload buffer.
        for (conflict, choice) in &choices {
            hash.update(conflict.as_bytes());
            serde_json::to_writer(HashWriter(&mut hash), choice)
                .map_err(|_| Error::Invalid("integration choice commitment"))?;
        }
        let commitment = ContentId::from_bytes(hash.finalize().into());
        session.ready()?;
        let observation = observe(observed.as_deref().unwrap_or_default())?;
        Ok((
            RebaseIntegrationCandidate::Changed(PreparedIntegrationCandidate {
                _lease: lease,
                request,
                commitment,
                base: self.base.revision,
                ours: self.ours.revision,
                theirs: self.theirs.revision,
                plan: self.plan.id,
                charged_bytes: used,
            }),
            observation,
        ))
    }
}
struct CandidateMode {
    retain_empty_revision: bool,
    observe_delta: bool,
}

fn observe_change<'a>(
    changes: &mut Option<Vec<IndexChange<'a>>>,
    max_changes: usize,
    key: &'a RecordKey,
    replacement: Option<&'a [u8]>,
) -> Result<()> {
    let Some(changes) = changes else {
        return Ok(());
    };
    // The caller has reserved the complete metadata bound. Check before the
    // first allocation and every push; ordinary candidate paths never allocate
    // this vector or copy any native key/value for observation.
    if changes.len() >= max_changes {
        return Err(Error::Limit("integration observed changes"));
    }
    if changes.capacity() == 0 {
        max_changes
            .checked_mul(size_of::<IndexChange<'_>>())
            .ok_or(Error::Limit("integration observed change bytes"))?;
        changes
            .try_reserve_exact(max_changes)
            .map_err(|_| Error::Limit("integration observed change bytes"))?;
    }
    changes.push(IndexChange { key, replacement });
    Ok(())
}

enum SelectedRecord<'a> {
    Stored(&'a StoredRow),
    Edited { key: &'a RecordKey, raw: &'a [u8] },
}
impl<'a> SelectedRecord<'a> {
    fn key(&self) -> &'a RecordKey {
        match self {
            Self::Stored(row) => &row.key,
            Self::Edited { key, .. } => key,
        }
    }
    fn raw(&self) -> &'a [u8] {
        match self {
            Self::Stored(row) => row.value.raw(),
            Self::Edited { raw, .. } => raw,
        }
    }
    fn envelope_len(&self) -> Result<usize> {
        match self {
            Self::Stored(row) => Ok(row.value.envelope.len()),
            Self::Edited { key, raw } => add(
                add(
                    super::super::RECORD.len() + 5,
                    key.key_len(),
                    "integration candidate bytes",
                )?,
                raw.len(),
                "integration candidate bytes",
            ),
        }
    }
    fn envelope(&self) -> Result<Vec<u8>> {
        match self {
            Self::Stored(row) => Ok(row.value.envelope.clone()),
            Self::Edited { key, raw } => Ok(super::super::encoded(key, raw)?.1),
        }
    }
}
fn selected_record<'a>(
    row: &'a LogicalRow,
    choice: Option<&'a RecordResolutionChoice>,
) -> Result<Option<SelectedRecord<'a>>> {
    if let Some(RecordResolutionChoice::Edited { key, raw }) = choice {
        return Ok(Some(SelectedRecord::Edited { key, raw }));
    }
    let choice = choice.map(|choice| match choice {
        RecordResolutionChoice::Base => crate::merge::ResolutionChoice::Base,
        RecordResolutionChoice::Ours => crate::merge::ResolutionChoice::Ours,
        RecordResolutionChoice::Theirs => crate::merge::ResolutionChoice::Theirs,
        RecordResolutionChoice::Delete => crate::merge::ResolutionChoice::Delete,
        RecordResolutionChoice::Edited { .. } => unreachable!("handled edited alternative"),
    });
    let selected = delta_merge::selected(&row.versions, choice)?;
    selected
        .map(|selected| {
            [&row.versions.base, &row.versions.ours, &row.versions.theirs]
                .iter()
                .zip(&row.values)
                .find_map(|(summary, value)| {
                    (summary.as_ref() == Some(selected))
                        .then_some(value.as_ref())
                        .flatten()
                })
                .map(SelectedRecord::Stored)
                .ok_or(Error::Invalid("integration selected alternative missing"))
        })
        .transpose()
}
struct HashWriter<'a>(&'a mut Sha256);
impl io::Write for HashWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn preflight_change(
    count: usize,
    used: usize,
    value: usize,
    limits: IntegrationPreviewLimits,
    core_max: usize,
) -> Result<()> {
    if count >= limits.max_candidate_changes.min(core_max) {
        return Err(Error::Limit("integration candidate changes"));
    }
    let next = add(
        used,
        add(size_of::<Change>(), value, "integration candidate bytes")?,
        "integration candidate bytes",
    )?;
    if next > limits.max_candidate_bytes {
        return Err(Error::Limit("integration candidate bytes"));
    }
    Ok(())
}
fn push_change(
    changes: &mut Vec<Change>,
    used: &mut usize,
    limits: IntegrationPreviewLimits,
    core_max: usize,
    change: Change,
) -> Result<()> {
    preflight_change(
        changes.len(),
        *used,
        change.value.as_ref().map_or(0, Vec::len),
        limits,
        core_max,
    )?;
    *used = add(
        *used,
        add(
            size_of::<Change>(),
            change.value.as_ref().map_or(0, Vec::len),
            "integration candidate bytes",
        )?,
        "integration candidate bytes",
    )?;
    changes.push(change);
    Ok(())
}

fn request_encoding_bound(request: &CommitRequest) -> Result<usize> {
    let mut size = b"gitb/local-draft-request/v1\0".len() + 16 + 16 + 8 + 33 + 8 + 8;
    size = add(
        size,
        add(
            request.branch.len(),
            request.message.len(),
            "integration canonical request bytes",
        )?,
        "integration canonical request bytes",
    )?;
    for change in &request.changes {
        size = add(size, 16 + 33 + 1, "integration canonical request bytes")?;
        if let Some(value) = &change.value {
            size = add(
                size,
                add(8, value.len(), "integration canonical request bytes")?,
                "integration canonical request bytes",
            )?;
        }
    }
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AdapterLimits, NativeSnapshot,
        merge::ResolutionChoice,
        repository::session::{NativeBatch, NativeRecordChange, SessionLimits},
        repository::{ImportRequest, import_snapshot, load_snapshot},
    };
    use gitb_core::{ProjectId, Repository};
    fn tx(n: u8) -> TransactionId {
        TransactionId::from_bytes([n; 16])
    }
    fn element(marker: u8) -> Vec<u8> {
        vec![1, 0x82, 0xa2, b'i', b'd', 7, 0xa1, b'x', marker]
    }
    fn snapshot() -> NativeSnapshot {
        NativeSnapshot {
            records: [
                (RecordKey::Meta("format".into()), b"bimopen".to_vec()),
                (
                    RecordKey::Meta("version".into()),
                    2u32.to_le_bytes().to_vec(),
                ),
                (RecordKey::Meta("header".into()), vec![0x80]),
                (RecordKey::Meta("alpha".into()), vec![1]),
                (RecordKey::Meta("beta".into()), vec![1]),
                (RecordKey::Element(7), element(1)),
                (RecordKey::Blob(vec![0, 255]), vec![0xc1, 255]),
                (RecordKey::Family(9), vec![0xc1, 9]),
            ]
            .into(),
        }
    }
    struct Fixture {
        repository: Repository,
        base: ContentId,
        ours: ContentId,
        theirs: ContentId,
        _directory: tempfile::TempDir,
    }
    impl Fixture {
        fn from(ours: NativeSnapshot, theirs: NativeSnapshot) -> Self {
            let mut builder = tempfile::Builder::new();
            builder.prefix("integration-producer-");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(std::fs::Permissions::from_mode(0o700));
            }
            let directory = builder.tempdir().unwrap();
            let mut repository = Repository::create(
                directory.path().join("model"),
                ProjectId::from_bytes([99; 16]),
            )
            .unwrap();
            let base = import_snapshot(
                &mut repository,
                &snapshot(),
                &ImportRequest {
                    branch: "main".into(),
                    transaction: tx(1),
                    expected_head: None,
                    message: "Producer fixture".into(),
                },
                AdapterLimits::default(),
            )
            .unwrap()
            .revision
            .unwrap();
            repository.create_branch("other", Some(base)).unwrap();
            let ours = import_snapshot(
                &mut repository,
                &ours,
                &ImportRequest {
                    branch: "main".into(),
                    transaction: tx(2),
                    expected_head: Some(base),
                    message: "Ours".into(),
                },
                AdapterLimits::default(),
            )
            .unwrap()
            .revision
            .unwrap();
            let theirs = import_snapshot(
                &mut repository,
                &theirs,
                &ImportRequest {
                    branch: "other".into(),
                    transaction: tx(3),
                    expected_head: Some(base),
                    message: "Theirs".into(),
                },
                AdapterLimits::default(),
            )
            .unwrap()
            .revision
            .unwrap();
            Self {
                repository,
                base,
                ours,
                theirs,
                _directory: directory,
            }
        }
        fn new() -> Self {
            let mut ours = snapshot();
            ours.records.insert(RecordKey::Element(7), element(2));
            let mut theirs = snapshot();
            theirs
                .records
                .insert(RecordKey::Meta("beta".into()), vec![3]);
            theirs.records.insert(RecordKey::Family(9), vec![0xc1, 3]);
            Self::from(ours, theirs)
        }
        fn open(&self, limits: SessionLimits) -> NativeEditSession<'_> {
            NativeEditSession::open(&self.repository, "main".into(), self.base, limits).unwrap()
        }
    }
    #[test]
    fn complete_delta_candidate_matches_full_native_rows_without_changing_session_cursor() {
        let fixture = Fixture::new();
        let session = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        assert!(preview.plan().conflicts.is_empty());
        assert_eq!(preview.work().logical_keys, 3);
        assert_eq!(session.pending().unwrap().batches, 1);
        let candidate = preview
            .prepare_candidate(&session, &[], tx(4), "Resolved whole records")
            .unwrap();
        assert_eq!(candidate.request().expected_head, Some(fixture.ours));
        assert_eq!(candidate.request().changes.len(), 2);
        assert_eq!(session.pending().unwrap().batches, 2);
        let receipt = fixture
            .repository
            .commit_in_local_draft_profile(candidate.request())
            .unwrap();
        assert!(!receipt.replayed);
        assert_eq!(session.baseline().revision, fixture.base);
        let mut expected = snapshot();
        expected.records.insert(RecordKey::Element(7), element(2));
        expected
            .records
            .insert(RecordKey::Meta("beta".into()), vec![3]);
        expected.records.insert(RecordKey::Family(9), vec![0xc1, 3]);
        assert_eq!(
            load_snapshot(
                &fixture.repository,
                receipt.revision,
                AdapterLimits::default()
            )
            .unwrap(),
            expected
        );
        drop(candidate);
        drop(preview);
        assert_eq!(session.pending().unwrap().batches, 0);
    }
    #[test]
    fn shared_endpoint_and_neighborhood_work_caps_are_exact_and_fail_without_leaking() {
        let fixture = Fixture::new();
        let session = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        let work = preview.work();
        let plan_bytes = serde_json::to_vec(preview.plan()).unwrap().len();
        drop(preview);
        let mut exact = IntegrationPreviewLimits::default();
        exact.comparison.core.max_node_reads =
            work.ours.core.nodes_read + work.theirs.core.nodes_read;
        exact.comparison.core.max_read_bytes =
            work.ours.core.node_bytes + work.theirs.core.node_bytes;
        exact.comparison.core.max_work = work.ours.core.work + work.theirs.core.work;
        exact.comparison.core.max_changes = work.ours.core.changes + work.theirs.core.changes;
        exact.comparison.core.max_pending_work = work
            .ours
            .core
            .peak_pending_work
            .max(work.theirs.core.peak_pending_work);
        exact.comparison.max_point_reads = work.point_reads;
        exact.comparison.max_envelope_bytes = work.envelope_bytes;
        exact.comparison.max_staged_bytes = work.staging_bytes_charged;
        exact.max_logical_keys = work.logical_keys;
        exact.max_plan_bytes = plan_bytes;
        let success = session
            .prepare_integration(fixture.ours, fixture.theirs, exact)
            .unwrap();
        assert_eq!(
            success.work().staging_bytes_charged,
            work.staging_bytes_charged
        );
        drop(success);
        for cap in 0..10 {
            let mut short = exact;
            match cap {
                0 => short.comparison.core.max_node_reads -= 1,
                1 => short.comparison.core.max_read_bytes -= 1,
                2 => short.comparison.core.max_work -= 1,
                3 => short.comparison.core.max_changes -= 1,
                4 => short.comparison.core.max_pending_work -= 1,
                5 => short.comparison.max_point_reads -= 1,
                6 => short.comparison.max_envelope_bytes -= 1,
                7 => short.comparison.max_staged_bytes -= 1,
                8 => short.max_logical_keys -= 1,
                9 => short.max_plan_bytes -= 1,
                _ => unreachable!(),
            }
            assert!(
                session
                    .prepare_integration(fixture.ours, fixture.theirs, short)
                    .is_err(),
                "cap {cap}"
            );
            assert_eq!(session.pending().unwrap().batches, 0);
            assert_eq!(session.pending().unwrap().bytes, 0);
            assert_eq!(session.baseline().revision, fixture.base);
        }
    }
    #[test]
    fn preview_candidate_association_and_shared_reservations_survive_rejection_and_drop() {
        let fixture = Fixture::new();
        let session = fixture.open(SessionLimits {
            max_pending_batches: 1,
            ..Default::default()
        });
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        assert!(
            preview
                .prepare_candidate(&session, &[], tx(4), "No remaining slot")
                .is_err()
        );
        assert_eq!(session.pending().unwrap().batches, 1);
        let other = fixture.open(SessionLimits::default());
        assert!(
            preview
                .prepare_candidate(&other, &[], tx(4), "Foreign owner")
                .is_err()
        );
        assert_eq!(other.pending().unwrap().batches, 0);
        drop(preview);
        assert_eq!(session.pending().unwrap().batches, 0);
        drop(
            session
                .prepare_integration(
                    fixture.ours,
                    fixture.theirs,
                    IntegrationPreviewLimits::default(),
                )
                .unwrap(),
        );
    }
    #[test]
    fn candidate_changes_and_cumulative_encoding_bytes_have_exact_boundaries() {
        let fixture = Fixture::new();
        let session = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        let candidate = preview
            .prepare_candidate(&session, &[], tx(4), "Candidate bound")
            .unwrap();
        let required = candidate.staging_bytes_charged();
        let changes = candidate.request().changes.len();
        drop(candidate);
        drop(preview);
        let exact = IntegrationPreviewLimits {
            max_candidate_changes: changes,
            max_candidate_bytes: required,
            ..Default::default()
        };
        let preview = session
            .prepare_integration(fixture.ours, fixture.theirs, exact)
            .unwrap();
        let candidate = preview
            .prepare_candidate(&session, &[], tx(4), "Candidate bound")
            .unwrap();
        assert_eq!(candidate.staging_bytes_charged(), required);
        drop(candidate);
        drop(preview);
        for limits in [
            IntegrationPreviewLimits {
                max_candidate_bytes: required - 1,
                ..exact
            },
            IntegrationPreviewLimits {
                max_candidate_changes: changes - 1,
                ..exact
            },
        ] {
            let preview = session
                .prepare_integration(fixture.ours, fixture.theirs, limits)
                .unwrap();
            assert!(
                preview
                    .prepare_candidate(&session, &[], tx(4), "Candidate bound")
                    .is_err()
            );
            assert_eq!(session.pending().unwrap().batches, 1);
            drop(preview);
            assert_eq!(session.pending().unwrap().batches, 0);
        }
    }
    #[test]
    fn unchanged_candidate_uses_exact_same_manifest_and_creates_a_real_revision() {
        let fixture = Fixture::new();
        let session = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.ours,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        let candidate = preview
            .prepare_candidate(&session, &[], tx(4), "Retain identical integration result")
            .unwrap();
        assert_eq!(candidate.request().changes.len(), 1);
        assert_eq!(
            candidate.request().changes[0].element,
            super::super::super::manifest_id()
        );
        let receipt = fixture
            .repository
            .commit_in_local_draft_profile(candidate.request())
            .unwrap();
        assert_ne!(receipt.revision, fixture.ours);
        assert_eq!(
            fixture
                .repository
                .bounded_revision(receipt.revision)
                .unwrap()
                .root,
            fixture
                .repository
                .bounded_revision(fixture.ours)
                .unwrap()
                .root
        );
    }
    #[test]
    fn adopted_and_fresh_batch_clean_state_are_private_exact_observations() {
        for (key, value) in [
            (RecordKey::Journal(7), vec![]),
            (RecordKey::Meta("journal_header".into()), vec![0x80]),
        ] {
            let fixture = Fixture::new();
            let mut session = NativeEditSession::open(
                &fixture.repository,
                "main".into(),
                fixture.ours,
                SessionLimits::default(),
            )
            .unwrap();
            let (id, bytes) = super::super::super::encoded(&key, &value).unwrap();
            let dirty = fixture
                .repository
                .commit(&CommitRequest {
                    branch: "main".into(),
                    transaction: tx(5),
                    expected_head: Some(fixture.ours),
                    message: "Working journal only".into(),
                    changes: vec![Change {
                        element: id,
                        expected: None,
                        value: Some(bytes),
                    }],
                })
                .unwrap();
            let comparison = session
                .prepare_comparison(
                    dirty.revision,
                    NativeState::Saved,
                    ComparisonLimits {
                        max_staged_bytes: 1 << 20,
                        ..Default::default()
                    },
                )
                .unwrap();
            session.adopt_comparison(&comparison).unwrap();
            drop(comparison);
            assert!(
                session
                    .prepare_integration(
                        dirty.revision,
                        dirty.revision,
                        IntegrationPreviewLimits::default()
                    )
                    .is_err()
            );
            let expected = session
                .read_record(&key, 1024)
                .unwrap()
                .unwrap()
                .expected_record;
            let batch = session
                .prepare(NativeBatch {
                    projection: 1,
                    native_version: 2,
                    project: fixture.repository.project(),
                    branch: "main".into(),
                    expected_head: dirty.revision,
                    transaction: tx(6),
                    message: "Remove complete working row".into(),
                    changes: vec![NativeRecordChange {
                        key,
                        expected_record: Some(expected),
                        replacement: None,
                    }],
                })
                .unwrap();
            let clean = session.commit(&batch).unwrap();
            drop(batch);
            drop(
                session
                    .prepare_integration(
                        clean.receipt.revision,
                        clean.receipt.revision,
                        IntegrationPreviewLimits::default(),
                    )
                    .unwrap(),
            );
            assert_eq!(session.pending().unwrap().batches, 0);
        }
    }
    #[test]
    fn unresolved_and_mandatory_metadata_deletion_candidates_are_not_certificates() {
        let mut ours = snapshot();
        ours.records
            .insert(RecordKey::Meta("header".into()), vec![0x81, 0xa1, b'x', 1]);
        let mut theirs = snapshot();
        theirs
            .records
            .insert(RecordKey::Meta("header".into()), vec![0x81, 0xa1, b'x', 2]);
        let fixture = Fixture::from(ours, theirs);
        let session = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        assert_eq!(preview.plan().conflicts.len(), 1);
        assert!(
            preview
                .prepare_candidate(&session, &[], tx(4), "Unresolved")
                .is_err()
        );
        let choice = MergeResolution {
            conflict: preview.plan().conflicts[0].id,
            choice: ResolutionChoice::Delete,
        };
        assert!(
            preview
                .prepare_candidate(&session, &[choice], tx(4), "Invalid required metadata")
                .is_err()
        );
        assert_eq!(session.pending().unwrap().batches, 1);
        assert_eq!(fixture.repository.head("main").unwrap(), Some(fixture.ours));
    }
    #[test]
    fn nonempty_resolution_metadata_and_encoding_share_the_exact_candidate_cap() {
        let mut ours = snapshot();
        ours.records.insert(RecordKey::Element(7), element(2));
        let mut theirs = snapshot();
        theirs.records.insert(RecordKey::Element(7), element(3));
        let fixture = Fixture::from(ours, theirs);
        let session = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        assert_eq!(preview.plan().conflicts.len(), 1);
        let choices = [MergeResolution {
            conflict: preview.plan().conflicts[0].id,
            choice: ResolutionChoice::Ours,
        }];
        let candidate = preview
            .prepare_candidate(&session, &choices, tx(4), "Resolved cap")
            .unwrap();
        let required = candidate.staging_bytes_charged();
        assert_eq!(candidate.request().changes.len(), 1); // Same-value manifest.
        drop(candidate);
        drop(preview);
        for (bytes, succeeds) in [(required, true), (required - 1, false)] {
            let limits = IntegrationPreviewLimits {
                max_candidate_bytes: bytes,
                ..Default::default()
            };
            let preview = session
                .prepare_integration(fixture.ours, fixture.theirs, limits)
                .unwrap();
            let candidate = preview.prepare_candidate(&session, &choices, tx(4), "Resolved cap");
            assert_eq!(candidate.is_ok(), succeeds);
            if let Ok(candidate) = candidate {
                assert_eq!(candidate.staging_bytes_charged(), required);
                drop(candidate);
            }
            assert_eq!(session.pending().unwrap().batches, 1);
            drop(preview);
            assert_eq!(session.pending().unwrap().batches, 0);
        }
        // A cap below fixed ID metadata rejects before the validation/map path.
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits {
                    max_candidate_bytes: 1,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(matches!(
            preview.prepare_candidate(&session, &choices, tx(4), "Resolved cap"),
            Err(Error::Limit("integration candidate bytes"))
        ));
        assert_eq!(session.pending().unwrap().batches, 1);
    }
    #[test]
    fn rebase_changed_candidate_preserves_existing_request_identity_and_real_delta() {
        let fixture = Fixture::new();
        let session = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        let old = preview
            .prepare_candidate(&session, &[], tx(4), "Changed replay")
            .unwrap();
        let RebaseIntegrationCandidate::Changed(changed) = preview
            .prepare_rebase_candidate(&session, &[], tx(4), "Changed replay")
            .unwrap()
        else {
            panic!("nonempty resolved overlay must remain Changed")
        };
        assert_eq!(old.commitment(), changed.commitment());
        assert_eq!(
            gitb_core::draft::request_bytes(
                fixture.repository.project(),
                old.request(),
                session.core_limits
            )
            .unwrap(),
            gitb_core::draft::request_bytes(
                fixture.repository.project(),
                changed.request(),
                session.core_limits
            )
            .unwrap(),
        );
        assert_eq!(changed.request().changes.len(), 2);
        assert!(changed.request().changes.iter().all(|change| {
            change
                .value
                .as_ref()
                .map(|value| Repository::blob_id(value))
                != change.expected
        }));
        assert_eq!(session.pending().unwrap().batches, 3);
        drop(changed);
        drop(old);
        drop(preview);
        assert_eq!(session.pending().unwrap().batches, 0);
    }

    #[test]
    fn empty_rebase_overlay_retains_lease_without_minting_manifest_request() {
        let mut ours = snapshot();
        ours.records.insert(RecordKey::Element(7), element(2));
        let mut theirs = snapshot();
        theirs.records.insert(RecordKey::Element(7), element(3));
        let fixture = Fixture::from(ours, theirs);
        let session = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        let choices = [MergeResolution {
            conflict: preview.plan().conflicts[0].id,
            choice: ResolutionChoice::Ours,
        }];
        let old = preview
            .prepare_candidate(&session, &choices, tx(4), "Empty replay")
            .unwrap();
        assert_eq!(old.request().changes.len(), 1);
        assert_eq!(
            old.request().changes[0].element,
            super::super::super::manifest_id()
        );
        drop(old);
        let RebaseIntegrationCandidate::Empty(empty) = preview
            .prepare_rebase_candidate(&session, &choices, tx(4), "Empty replay")
            .unwrap()
        else {
            panic!("unchanged selected overlay must be Empty")
        };
        assert_eq!(session.pending().unwrap().batches, 2);
        assert_eq!(fixture.repository.head("main").unwrap(), Some(fixture.ours));
        drop(empty);
        assert_eq!(session.pending().unwrap().batches, 1);
        drop(preview);
        assert_eq!(session.pending().unwrap().batches, 0);
    }

    #[test]
    fn private_endpoint_transfer_checks_owner_and_only_advances_on_acknowledgment() {
        let fixture = Fixture::new();
        let mut session = fixture.open(SessionLimits::default());
        let mut other = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        assert!(preview.prepare_rebase_advance(&mut other).is_err());
        {
            let _unacknowledged = preview.prepare_rebase_advance(&mut session).unwrap();
        }
        assert_eq!(session.baseline().revision, fixture.base);
        let RebaseIntegrationCandidate::Changed(candidate) = preview
            .prepare_rebase_candidate(&session, &[], tx(4), "Endpoint transfer")
            .unwrap()
        else {
            panic!("expected real model changes")
        };
        let advance = preview.prepare_rebase_advance(&mut session).unwrap();
        let receipt = fixture
            .repository
            .commit_in_local_draft_profile(candidate.request())
            .unwrap();
        assert!(!receipt.replayed);
        advance.acknowledge();
        assert_eq!(session.baseline(), preview.theirs);
        assert_eq!(session.evidence, preview.theirs_evidence);
        assert_eq!(
            fixture.repository.head("main").unwrap(),
            Some(receipt.revision)
        );
        // The old private preview cannot rewind the advanced original cursor.
        assert!(preview.prepare_rebase_advance(&mut session).is_err());
        let next = session
            .prepare_integration(
                receipt.revision,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        assert_eq!(next.base(), fixture.theirs);
    }

    #[test]
    fn historical_rebase_openings_share_original_pending_ledger_and_limits() {
        let fixture = Fixture::new();
        let session = fixture.open(SessionLimits {
            max_pending_batches: 2,
            ..Default::default()
        });
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        let historical = session.open_rebase_history(fixture.theirs).unwrap();
        assert!(session.owner.shares_pending_pool(&historical.owner));
        assert!(
            !session
                .owner
                .association()
                .same_as(&historical.owner.association())
        );
        let historical_preview = historical
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        assert_eq!(session.pending().unwrap().batches, 2);
        assert!(session.reserve_rebase_bytes(1).is_err());
        assert!(historical.reserve_rebase_bytes(1).is_err());
        drop(historical_preview);
        let retained = historical.reserve_rebase_bytes(17).unwrap();
        assert_eq!(session.pending().unwrap().batches, 2);
        drop(retained);
        drop(preview);
        assert_eq!(session.pending().unwrap().batches, 0);
    }

    #[test]
    fn dirty_historical_baselines_and_retired_rebase_sessions_are_refused() {
        let mut dirty = snapshot();
        dirty.records.insert(RecordKey::Journal(7), Vec::new());
        let fixture = Fixture::from(dirty, snapshot());
        let mut session = fixture.open(SessionLimits::default());
        assert!(session.open_rebase_history(fixture.ours).is_err());
        assert_eq!(session.pending().unwrap().batches, 0);
        let dirty = NativeEditSession::open(
            &fixture.repository,
            "main".into(),
            fixture.ours,
            SessionLimits::default(),
        )
        .unwrap();
        assert!(dirty.check_rebase_ready().is_err());
        let preview = session
            .prepare_integration(
                fixture.base,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        preview
            .prepare_rebase_advance(&mut session)
            .unwrap()
            .retire();
        assert!(session.check_rebase_ready().is_err());
        assert!(session.reserve_rebase_bytes(1).is_err());
    }
    #[test]
    fn edited_rebase_equality_is_empty_and_owned_placement_preserves_exact_bytes() {
        let mut ours = snapshot();
        ours.records.insert(RecordKey::Element(7), element(2));
        let mut theirs = snapshot();
        theirs.records.insert(RecordKey::Element(7), element(3));
        let fixture = Fixture::from(ours.clone(), theirs);
        let session = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        let conflict = preview.plan().conflicts[0].id;
        let same = RecordResolution {
            conflict,
            choice: RecordResolutionChoice::Edited {
                key: RecordKey::Element(7),
                raw: element(2),
            },
        };
        {
            let result = preview
                .prepare_edited_rebase_candidate(&session, &[same], tx(4), "Actually empty")
                .unwrap();
            assert!(matches!(result, RebaseIntegrationCandidate::Empty(_)));
            assert_eq!(session.pending().unwrap().batches, 2);
        }
        assert_eq!(session.pending().unwrap().batches, 1);
        let exact = element(4);
        let edited = RecordResolution {
            conflict,
            choice: RecordResolutionChoice::Edited {
                key: RecordKey::Type(7),
                raw: exact.clone(),
            },
        };
        let candidate = preview
            .prepare_record_candidate(&session, &[edited], tx(5), "Edited placement")
            .unwrap();
        assert_eq!(candidate.request().changes.len(), 2);
        let receipt = fixture
            .repository
            .commit_in_local_draft_profile(candidate.request())
            .unwrap();
        ours.records.remove(&RecordKey::Element(7));
        ours.records.insert(RecordKey::Type(7), exact);
        assert_eq!(
            load_snapshot(
                &fixture.repository,
                receipt.revision,
                AdapterLimits::default()
            )
            .unwrap(),
            ours
        );
        assert_eq!(session.baseline().revision, fixture.base);
    }

    #[test]
    fn edited_partial_validation_rejects_foreign_identity_and_malformed_raw_without_leases() {
        let mut ours = snapshot();
        ours.records.insert(RecordKey::Element(7), element(2));
        let mut theirs = snapshot();
        theirs.records.insert(RecordKey::Element(7), element(3));
        let fixture = Fixture::from(ours, theirs);
        let session = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        let conflict = preview.plan().conflicts[0].id;
        for (key, raw) in [
            (RecordKey::Element(8), element(4)),
            (RecordKey::Element(7), vec![1, 0xc1]),
        ] {
            let resolution = RecordResolution {
                conflict,
                choice: RecordResolutionChoice::Edited { key, raw },
            };
            assert!(
                preview
                    .validate_record_resolutions(std::slice::from_ref(&resolution))
                    .is_err()
            );
            assert!(
                preview
                    .prepare_record_candidate(
                        &session,
                        &[resolution],
                        tx(4),
                        "Invalid edited input"
                    )
                    .is_err()
            );
            assert_eq!(session.pending().unwrap().batches, 1);
            assert_eq!(fixture.repository.head("main").unwrap(), Some(fixture.ours));
        }
    }

    #[test]
    fn observed_legacy_delta_is_mapped_ours_relative_and_preserves_request_identity() {
        let mut ours = snapshot();
        ours.records.insert(RecordKey::Element(7), element(2));
        let mut theirs = snapshot();
        theirs.records.remove(&RecordKey::Element(7));
        theirs.records.insert(RecordKey::Type(7), element(3));
        theirs
            .records
            .insert(RecordKey::Meta("beta".into()), vec![3]);
        let fixture = Fixture::from(ours, theirs);
        let session = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        let _metadata_lease = session
            .reserve_rebase_bytes(
                preview.limits.max_candidate_changes * size_of::<IndexChange<'_>>(),
            )
            .unwrap();
        let choices = [MergeResolution {
            conflict: preview.plan().conflicts[0].id,
            choice: ResolutionChoice::Theirs,
        }];
        let ordinary = preview
            .prepare_rebase_candidate(&session, &choices, tx(4), "Observed mapped candidate")
            .unwrap();
        let RebaseIntegrationCandidate::Changed(ordinary) = ordinary else {
            panic!("placement must produce a changed candidate");
        };
        let expected_request = gitb_core::draft::request_bytes(
            fixture.repository.project(),
            ordinary.request(),
            session.core_limits,
        )
        .unwrap();
        let expected_commitment = ordinary.commitment();
        drop(ordinary);
        let (candidate, observed) = preview
            .prepare_rebase_candidate_observed(
                &session,
                &choices,
                tx(4),
                "Observed mapped candidate",
                |changes| {
                    Ok(changes
                        .iter()
                        .map(|change| (change.key.clone(), change.replacement.map(<[u8]>::to_vec)))
                        .collect::<BTreeMap<_, _>>())
                },
            )
            .unwrap();
        assert_eq!(
            observed,
            BTreeMap::from([
                (RecordKey::Element(7), None),
                (RecordKey::Type(7), Some(element(3))),
                (RecordKey::Meta("beta".into()), Some(vec![3])),
            ])
        );
        let RebaseIntegrationCandidate::Changed(candidate) = candidate else {
            panic!("observed placement must remain changed");
        };
        assert_eq!(candidate.commitment(), expected_commitment);
        assert_eq!(
            gitb_core::draft::request_bytes(
                fixture.repository.project(),
                candidate.request(),
                session.core_limits,
            )
            .unwrap(),
            expected_request
        );
        assert_eq!(candidate.request().expected_head, Some(fixture.ours));
        assert_eq!(session.baseline().revision, fixture.base);
        assert_eq!(fixture.repository.head("main").unwrap(), Some(fixture.ours));
    }

    #[test]
    fn observed_edited_delta_borrows_owned_raw_and_empty_has_no_native_change() {
        let mut ours = snapshot();
        ours.records.insert(RecordKey::Element(7), element(2));
        let mut theirs = snapshot();
        theirs.records.insert(RecordKey::Element(7), element(3));
        let fixture = Fixture::from(ours, theirs);
        let session = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        let _metadata_lease = session
            .reserve_rebase_bytes(
                preview.limits.max_candidate_changes * size_of::<IndexChange<'_>>(),
            )
            .unwrap();
        let conflict = preview.plan().conflicts[0].id;
        let choices = [RecordResolution {
            conflict,
            choice: RecordResolutionChoice::Edited {
                key: RecordKey::Type(7),
                raw: element(4),
            },
        }];
        let RecordResolutionChoice::Edited { key, raw } = &choices[0].choice else {
            unreachable!();
        };
        let (candidate, ()) = preview
            .prepare_edited_rebase_candidate_observed(
                &session,
                &choices,
                tx(4),
                "Borrow selected alternative",
                |changes| {
                    assert_eq!(changes.len(), 2);
                    assert_eq!(changes[0].key, &RecordKey::Element(7));
                    assert!(changes[0].replacement.is_none());
                    assert!(std::ptr::eq(changes[1].key, key));
                    assert!(std::ptr::eq(
                        changes[1].replacement.unwrap(),
                        raw.as_slice()
                    ));
                    Ok(())
                },
            )
            .unwrap();
        assert!(matches!(candidate, RebaseIntegrationCandidate::Changed(_)));
        drop(candidate);
        let unchanged = [RecordResolution {
            conflict,
            choice: RecordResolutionChoice::Edited {
                key: RecordKey::Element(7),
                raw: element(2),
            },
        }];
        let (candidate, count) = preview
            .prepare_edited_rebase_candidate_observed(
                &session,
                &unchanged,
                tx(5),
                "Genuine empty",
                |changes| Ok(changes.len()),
            )
            .unwrap();
        assert_eq!(count, 0);
        assert!(matches!(candidate, RebaseIntegrationCandidate::Empty(_)));
        drop(candidate);
        assert_eq!(session.pending().unwrap().batches, 2);
    }

    #[test]
    fn candidate_observer_runs_after_validation_and_failure_releases_candidate_lease() {
        let fixture = Fixture::new();
        let session = fixture.open(SessionLimits::default());
        let preview = session
            .prepare_integration(
                fixture.ours,
                fixture.theirs,
                IntegrationPreviewLimits::default(),
            )
            .unwrap();
        let _metadata_lease = session
            .reserve_rebase_bytes(
                preview.limits.max_candidate_changes * size_of::<IndexChange<'_>>(),
            )
            .unwrap();
        let before = session.pending().unwrap();
        let called = std::cell::Cell::new(false);
        let invalid = [MergeResolution {
            conflict: ContentId::from_bytes([255; 32]),
            choice: ResolutionChoice::Theirs,
        }];
        assert!(
            preview
                .prepare_rebase_candidate_observed(
                    &session,
                    &invalid,
                    tx(4),
                    "Rejected before observation",
                    |_| {
                        called.set(true);
                        Ok(())
                    },
                )
                .is_err()
        );
        assert!(!called.get());
        let failed = preview.prepare_rebase_candidate_observed(
            &session,
            &[],
            tx(4),
            "Observer refuses staged patch",
            |changes| {
                called.set(true);
                assert_eq!(changes.len(), 2);
                Err::<(), _>(Error::Limit("test index allowance"))
            },
        );
        assert!(matches!(failed, Err(Error::Limit("test index allowance"))));
        assert!(called.get());
        assert_eq!(session.pending().unwrap().batches, before.batches);
        assert_eq!(session.pending().unwrap().bytes, before.bytes);
        assert_eq!(session.baseline().revision, fixture.base);
        assert_eq!(fixture.repository.head("main").unwrap(), Some(fixture.ours));
    }
}
