// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Complete bounded native deltas and explicit in-memory adoption.
//! ID skipping does not establish current retained closure or semantic validity.
use super::super::{RECORD, decoded_record, encoded, manifest_id};
use super::owner_error;
use super::{
    Association, BaselineSummary, DepthEvidence, NativeEditSession, PendingLease, RevisionEvidence,
    add, fatal_core_error, read_limits, validate_replacement,
};
use crate::compare::{ChangeKind, DiffReport, ElementDifference, NativeState, RecordDifference};
use crate::{Error, RecordKey, Result, check_element};
use bimv_core::{ContentId, ElementId, tree};
use serde::Serialize;
use std::{collections::BTreeSet, mem::size_of};

#[derive(Clone, Copy, Debug)]
pub struct ComparisonLimits {
    pub core: tree::ChangeLimits,
    pub max_point_reads: usize,
    /// Cumulative accepted projected envelope bytes, counting repeated probes.
    pub max_envelope_bytes: usize,
    /// Cumulative logical staging charge; allocator slack/decoder scratch are separate.
    pub max_staged_bytes: usize,
    pub max_touched_ids: usize,
    /// Display samples only; complete events and validation are never truncated.
    pub max_samples: usize,
}
impl Default for ComparisonLimits {
    fn default() -> Self {
        Self {
            core: tree::ChangeLimits::default(),
            max_point_reads: 100_000,
            max_envelope_bytes: 64 << 20,
            max_staged_bytes: 64 << 20,
            max_touched_ids: 10_000,
            max_samples: 100,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct ComparisonWork {
    pub core: tree::ChangeReport,
    pub point_reads: usize,
    pub envelope_bytes: usize,
    pub staging_bytes_charged: usize,
    pub touched_ids: usize,
}
/// Exact owned projected envelope. No Clone/Deserialize or public constructor.
/// The raw slice borrows its retained envelope instead of duplicating payloads.
pub struct NativeComparisonValue {
    commitment: ContentId,
    envelope: Vec<u8>,
    raw_offset: usize,
}
impl NativeComparisonValue {
    pub fn raw(&self) -> &[u8] {
        &self.envelope[self.raw_offset..]
    }
    pub fn commitment(&self) -> ContentId {
        self.commitment
    }
}
impl std::fmt::Debug for NativeComparisonValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeComparisonValue")
            .field("commitment", &self.commitment)
            .field("raw_bytes", &self.raw().len())
            .finish()
    }
}
#[derive(Debug)]
pub struct RawRecordChange {
    pub key: RecordKey,
    pub before: Option<NativeComparisonValue>,
    pub after: Option<NativeComparisonValue>,
}
/// Opaque complete producer result, not a serialized validation certificate.
pub struct PreparedNativeComparison {
    association: Association,
    _lease: Option<PendingLease>,
    base: BaselineSummary,
    base_evidence: RevisionEvidence,
    target: BaselineSummary,
    pub(super) target_evidence: RevisionEvidence,
    events: Vec<RawRecordChange>,
    report: DiffReport,
    work: ComparisonWork,
}
impl PreparedNativeComparison {
    pub fn raw_events(&self) -> &[RawRecordChange] {
        &self.events
    }
    pub fn report(&self) -> &DiffReport {
        &self.report
    }
    pub fn work(&self) -> ComparisonWork {
        self.work
    }
    pub fn target(&self) -> BaselineSummary {
        self.target
    }
}
impl std::fmt::Debug for PreparedNativeComparison {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedNativeComparison")
            .field("base", &self.base.revision)
            .field("target", &self.target.revision)
            .field("raw_events", &self.events.len())
            .finish_non_exhaustive()
    }
}
#[derive(Clone, Copy, Debug, Serialize)]
pub struct AdoptionReport {
    pub base_revision: ContentId,
    pub target_revision: ContentId,
    /// A head observation at the final read, not a continuous freshness guarantee.
    pub observed_branch_head: ContentId,
    pub changed_cursor: bool,
}
#[derive(Clone, Copy)]
enum Side {
    Before,
    After,
}
#[derive(Clone, Copy)]
struct IdentityChange {
    element: ElementId,
    before: Option<ContentId>,
    after: Option<ContentId>,
}
struct ProbeValue {
    key: RecordKey,
    value: NativeComparisonValue,
}
struct StagingBudget {
    used: usize,
    max: usize,
}
impl StagingBudget {
    fn charge(&mut self, bytes: usize) -> Result<()> {
        let next = add(self.used, bytes, "native comparison staging bytes")?;
        if next > self.max {
            return Err(Error::Limit("native comparison staging bytes"));
        }
        self.used = next;
        Ok(())
    }
    fn remaining(&self) -> usize {
        self.max.saturating_sub(self.used)
    }
}
struct Producer<'a, 'repo> {
    session: &'a NativeEditSession<'repo>,
    target: ContentId,
    limits: ComparisonLimits,
    staging: StagingBudget,
    work: ComparisonWork,
}
impl Producer<'_, '_> {
    fn core_error(&self, error: bimv_core::Error) -> Error {
        if fatal_core_error(&error)
            || matches!(&error, bimv_core::Error::Limit("persistent tree depth"))
        {
            self.session.owner.retire();
        }
        Error::Core(error)
    }
    fn native_error(&self, side: Side, error: Error) -> Error {
        if matches!(side, Side::Before) && !matches!(&error, Error::Limit(_)) {
            self.session.owner.retire();
        }
        error
    }
    fn revision(&self, side: Side) -> ContentId {
        match side {
            Side::Before => self.session.current.revision,
            Side::After => self.target,
        }
    }
    fn probe(&mut self, side: Side, element: ElementId) -> Result<Option<ProbeValue>> {
        if self.work.point_reads >= self.limits.max_point_reads {
            return Err(Error::Limit("native comparison point reads"));
        }
        self.staging.charge(size_of::<ProbeValue>())?;
        self.work.point_reads += 1;
        let remaining = self
            .limits
            .max_envelope_bytes
            .saturating_sub(self.work.envelope_bytes);
        let cap = read_limits(self.session.limits.adapter)?
            .max_value_bytes
            .min(remaining)
            .min(self.staging.remaining());
        let bytes =
            match self
                .session
                .owner
                .repository()
                .value_bounded(self.revision(side), element, cap)
            {
                Ok(None) => return Ok(None),
                Ok(Some(bytes)) => bytes,
                Err(error) => return Err(self.core_error(error)),
            };
        self.staging.charge(bytes.len())?;
        self.work.envelope_bytes = add(
            self.work.envelope_bytes,
            bytes.len(),
            "native comparison envelope bytes",
        )?;
        // Bound owned native key bytes BEFORE decoded_record may copy a key.
        let framing = RECORD.len() + 4;
        if !bytes.starts_with(RECORD) {
            return Err(
                self.native_error(side, Error::Invalid("foreign native comparison envelope"))
            );
        }
        let length = bytes.get(RECORD.len()..framing).ok_or_else(|| {
            self.native_error(side, Error::Invalid("truncated native comparison key"))
        })?;
        let key_bytes = u32::from_be_bytes(length.try_into().expect("four bytes")) as usize;
        if key_bytes == 0 || key_bytes > bytes.len().saturating_sub(framing) {
            return Err(self.native_error(side, Error::Invalid("truncated native comparison key")));
        }
        if key_bytes.saturating_sub(1) > self.session.limits.adapter.max_key_bytes {
            return Err(Error::Limit("native record key bytes"));
        }
        self.staging.charge(key_bytes)?;
        let validation = crate::validation::RecordValidation::new(self.session.limits.adapter);
        let (key, raw) = decoded_record(
            element,
            &bytes,
            self.session.current.project,
            self.session.limits.adapter,
            &validation,
        )
        .map_err(|error| self.native_error(side, error))?
        .ok_or_else(|| {
            self.native_error(side, Error::Invalid("unexpected comparison manifest probe"))
        })?;
        if let Err(error) = validate_replacement(&key, Some(raw), self.session.limits.adapter) {
            return Err(self.native_error(side, error));
        }
        let raw_offset = bytes.len() - raw.len();
        let commitment = bimv_core::Repository::blob_id(&bytes);
        Ok(Some(ProbeValue {
            key,
            value: NativeComparisonValue {
                commitment,
                envelope: bytes,
                raw_offset,
            },
        }))
    }
    fn event_value(
        &mut self,
        side: Side,
        element: ElementId,
        expected: Option<ContentId>,
    ) -> Result<Option<ProbeValue>> {
        let Some(expected) = expected else {
            return Ok(None);
        };
        let value = self
            .probe(side, element)?
            .ok_or(Error::Invalid("native comparison event preimage missing"))?;
        if value.value.commitment != expected {
            self.session.owner.retire();
            return Err(Error::Invalid(
                "native comparison event commitment mismatch",
            ));
        }
        Ok(Some(value))
    }
    fn key_value(&mut self, side: Side, key: RecordKey) -> Result<Option<NativeComparisonValue>> {
        let element = encoded(&key, &[])?.0;
        let value = self.probe(side, element)?;
        value
            .map(|value| {
                if value.key != key {
                    return Err(Error::Invalid("native comparison projected key collision"));
                }
                Ok(value.value)
            })
            .transpose()
    }
    fn effective(
        &mut self,
        side: Side,
        id: u64,
        state: NativeState,
    ) -> Result<Option<NativeComparisonValue>> {
        let mut saved = None;
        for key in [
            RecordKey::Element(id),
            RecordKey::Type(id),
            RecordKey::View(id),
        ] {
            if let Some(value) = self.key_value(side, key)? {
                if saved.is_some() {
                    return Err(Error::Invalid(
                        "duplicate comparison native element identity",
                    ));
                }
                saved = Some(value);
            }
        }
        if matches!(state, NativeState::Recovered)
            && let Some(journal) = self.key_value(side, RecordKey::Journal(id))?
        {
            return Ok((!journal.raw().is_empty()).then_some(journal));
        }
        Ok(saved)
    }
}
fn change_kind(before: bool, after: bool) -> ChangeKind {
    match (before, after) {
        (false, true) => ChangeKind::Added,
        (true, false) => ChangeKind::Removed,
        _ => ChangeKind::Modified,
    }
}
fn preview(value: Option<&NativeComparisonValue>, id: u64) -> Result<(Option<String>, bool)> {
    let kind = value
        .map(|value| check_element(value.raw(), id))
        .transpose()?
        .and_then(|value| value.kind);
    Ok(match kind {
        None => (None, false),
        Some(kind) => {
            let mut end = kind.len().min(256);
            while !kind.is_char_boundary(end) {
                end -= 1;
            }
            (Some(kind[..end].to_owned()), end < kind.len())
        }
    })
}
fn target_depth(before: DepthEvidence, report: tree::ChangeReport) -> Result<DepthEvidence> {
    let skipped = if report.equal_subtrees_skipped > 0 {
        let depth = before.bound().ok_or(Error::Invalid(
            "native comparison requires complete depth validation",
        ))?;
        Some(
            depth
                .checked_add(report.max_positive_skipped_depth_shift)
                .ok_or(Error::Limit("native comparison depth arithmetic"))?,
        )
    } else {
        None
    };
    let depth = report
        .max_loaded_after_depth
        .into_iter()
        .chain(skipped)
        .max()
        .ok_or(Error::Invalid("empty native comparison target"))?;
    if depth > tree::MAX_DEPTH {
        return Err(Error::Invalid(
            "native comparison requires complete depth validation",
        ));
    }
    Ok(if skipped.is_some() {
        DepthEvidence::PreservedUpperBound(depth)
    } else {
        DepthEvidence::ObservedExact(depth)
    })
}
impl NativeEditSession<'_> {
    /// Build a complete owned delta. No user callback or cursor update occurs.
    /// Unknown skipped depth or conservative overflow refuses preparation; no
    /// implicit complete target scan is performed by this API.
    pub fn prepare_comparison(
        &self,
        target: ContentId,
        state: NativeState,
        limits: ComparisonLimits,
    ) -> Result<PreparedNativeComparison> {
        self.ready()?;
        let reservation = add(
            size_of::<PreparedNativeComparison>(),
            limits.max_staged_bytes,
            "native comparison pending bytes",
        )?;
        let lease = self.owner.reserve(reservation).map_err(owner_error)?;
        self.prepare_comparison_inner(target, state, limits, Some(lease))
    }
    // An integration owns a covering aggregate lease before calling this private
    // path. No independently usable result escapes without that owner.
    pub(super) fn prepare_comparison_inner(
        &self,
        target: ContentId,
        state: NativeState,
        limits: ComparisonLimits,
        lease: Option<PendingLease>,
    ) -> Result<PreparedNativeComparison> {
        self.ready()?;
        let before = self
            .owner
            .repository()
            .bounded_revision_envelope(self.current.revision)
            .map_err(|error| {
                if fatal_core_error(&error) {
                    self.owner.retire();
                }
                Error::Core(error)
            })?;
        let after = self
            .owner
            .repository()
            .bounded_revision_envelope(target)
            .map_err(|error| {
                if fatal_core_error(&error) {
                    self.owner.retire();
                }
                Error::Core(error)
            })?;
        if self
            .evidence
            .root
            .is_some_and(|root| Some(root) != before.root())
        {
            self.owner.retire();
            return Err(Error::Invalid("native comparison baseline root mismatch"));
        }
        let target_root = after
            .root()
            .ok_or(Error::Invalid("empty native comparison target"))?;
        let mut staging = StagingBudget {
            used: 0,
            max: limits.max_staged_bytes,
        };
        let mut identities = Vec::new();
        let mut callback_limit = false;
        let structural = self.owner.repository().visit_changes(
            self.current.revision,
            target,
            limits.core,
            |element, before, after| {
                if staging.charge(size_of::<IdentityChange>()).is_err() {
                    callback_limit = true;
                    return Err(bimv_core::Error::Limit("native comparison staging bytes"));
                }
                identities.push(IdentityChange {
                    element,
                    before,
                    after,
                });
                Ok(())
            },
        );
        if callback_limit {
            return Err(Error::Limit("native comparison staging bytes"));
        }
        let mut producer = Producer {
            session: self,
            target,
            limits,
            staging,
            work: ComparisonWork::default(),
        };
        producer.work.core = structural.map_err(|error| producer.core_error(error))?;
        let depth = target_depth(self.evidence.depth, producer.work.core)?;
        let mut target_summary = self.current;
        let mut target_clean = self.evidence.clean;
        target_summary.revision = target;
        let mut events = Vec::new();
        let mut touched = BTreeSet::new();
        for identity in identities {
            if identity.element == manifest_id() {
                return Err(Error::Invalid("changed native comparison manifest"));
            }
            let before = producer.event_value(Side::Before, identity.element, identity.before)?;
            let after = producer.event_value(Side::After, identity.element, identity.after)?;
            if let (Some(before), Some(after)) = (&before, &after)
                && before.key != after.key
            {
                return Err(Error::Invalid(
                    "native comparison projected identity collision",
                ));
            }
            let key_ref = &before
                .as_ref()
                .or(after.as_ref())
                .ok_or(Error::Invalid("empty native comparison event"))?
                .key;
            producer.staging.charge(key_ref.key_len())?;
            let key = key_ref.clone();
            // Presence validation must include deleted mandatory rows. An
            // absent after value does not pass through probe's payload checks.
            if after.is_none() {
                validate_replacement(&key, None, self.limits.adapter)?;
            }
            target_clean.transition(&key, before.is_some(), after.is_some())?;
            if let Some(before) = &before {
                target_summary.records = target_summary
                    .records
                    .checked_sub(1)
                    .ok_or(Error::Invalid("native comparison count underflow"))?;
                target_summary.bytes = target_summary
                    .bytes
                    .checked_sub(add(
                        key.key_len(),
                        before.value.raw().len(),
                        "native comparison raw bytes",
                    )?)
                    .ok_or(Error::Invalid("native comparison byte underflow"))?;
            }
            if let Some(after) = &after {
                target_summary.records =
                    add(target_summary.records, 1, "native comparison raw count")?;
                target_summary.bytes = add(
                    target_summary.bytes,
                    add(
                        key.key_len(),
                        after.value.raw().len(),
                        "native comparison raw bytes",
                    )?,
                    "native comparison raw bytes",
                )?;
                target_summary.max_key_bytes_upper_bound =
                    target_summary.max_key_bytes_upper_bound.max(key.key_len());
                target_summary.max_record_bytes_upper_bound = target_summary
                    .max_record_bytes_upper_bound
                    .max(after.value.raw().len());
            }
            if let RecordKey::Element(id)
            | RecordKey::Type(id)
            | RecordKey::View(id)
            | RecordKey::Journal(id) = &key
                && !touched.contains(id)
            {
                if touched.len() >= limits.max_touched_ids {
                    return Err(Error::Limit("native comparison touched identities"));
                }
                producer.staging.charge(size_of::<u64>())?;
                touched.insert(*id);
            }
            producer.staging.charge(size_of::<RawRecordChange>())?;
            events.push(RawRecordChange {
                key,
                before: before.map(|value| value.value),
                after: after.map(|value| value.value),
            });
        }
        events.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        if events.windows(2).any(|pair| pair[0].key == pair[1].key) {
            return Err(Error::Invalid("duplicate native comparison raw key"));
        }
        if target_summary.records > self.limits.adapter.max_records
            || target_summary.bytes > self.limits.adapter.max_total_bytes
        {
            return Err(Error::Limit("native comparison target totals"));
        }
        let mut report = DiffReport {
            native_codec: "bimopen-native-v2/adapter-v1",
            state,
            changed_records: events.len(),
            changed_elements: 0,
            records: Vec::new(),
            elements: Vec::new(),
            records_truncated: false,
            elements_truncated: false,
        };
        for event in events.iter().take(limits.max_samples) {
            producer.staging.charge(add(
                size_of::<RecordDifference>(),
                event.key.key_len(),
                "native comparison sample bytes",
            )?)?;
            report.records.push(RecordDifference {
                key: event.key.clone(),
                change: change_kind(event.before.is_some(), event.after.is_some()),
            });
        }
        producer.work.touched_ids = touched.len();
        for id in touched {
            let before = producer.effective(Side::Before, id, state)?;
            let after = producer.effective(Side::After, id, state)?;
            if before.as_ref().map(|value| value.raw()) == after.as_ref().map(|value| value.raw()) {
                continue;
            }
            report.changed_elements = add(
                report.changed_elements,
                1,
                "native comparison changed elements",
            )?;
            if report.elements.len() < limits.max_samples {
                // Decimal u64 ID and two bounded kind previews, before copying.
                producer.staging.charge(add(
                    size_of::<ElementDifference>(),
                    20 + 512,
                    "native comparison sample bytes",
                )?)?;
                let (before_kind, before_kind_truncated) = preview(before.as_ref(), id)?;
                let (after_kind, after_kind_truncated) = preview(after.as_ref(), id)?;
                report.elements.push(ElementDifference {
                    id: id.to_string(),
                    change: change_kind(before.is_some(), after.is_some()),
                    before_kind,
                    after_kind,
                    before_kind_truncated,
                    after_kind_truncated,
                });
            }
        }
        report.records_truncated = report.changed_records > report.records.len();
        report.elements_truncated = report.changed_elements > report.elements.len();
        self.ready()?;
        producer.work.staging_bytes_charged = producer.staging.used;
        Ok(PreparedNativeComparison {
            association: self.owner.association(),
            _lease: lease,
            base: self.current,
            base_evidence: self.evidence,
            target: target_summary,
            target_evidence: RevisionEvidence {
                revision: target,
                root: Some(target_root),
                depth,
                clean: target_clean,
            },
            events,
            report,
            work: producer.work,
        })
    }
    /// Explicit consumer acknowledgment. This changes only in-memory evidence.
    /// Strict repeat contract: a token whose nontrivial adoption already moved
    /// the cursor fails its old-base guard; it can never rewind a newer cursor.
    pub fn adopt_comparison(
        &mut self,
        prepared: &PreparedNativeComparison,
    ) -> Result<AdoptionReport> {
        self.ready()?;
        if !self.owner.matches(&prepared.association) {
            return Err(Error::Invalid(
                "comparison belongs to another native session",
            ));
        }
        if self.current != prepared.base || self.evidence != prepared.base_evidence {
            return Err(bimv_core::Error::HeadChanged.into());
        }
        let observed = self
            .owner
            .repository()
            .head(self.owner.branch())
            .map_err(|error| {
                if fatal_core_error(&error) {
                    self.owner.retire();
                }
                Error::Core(error)
            })?;
        if observed != Some(prepared.target.revision) {
            return Err(bimv_core::Error::HeadChanged.into());
        }
        let result = AdoptionReport {
            base_revision: self.current.revision,
            target_revision: prepared.target.revision,
            observed_branch_head: prepared.target.revision,
            changed_cursor: self.current.revision != prepared.target.revision,
        };
        // All fallible reads/checks are above. No allocation/provider operation
        // may follow replacement or turn a completed cursor advance into Err.
        self.current = prepared.target;
        self.evidence = prepared.target_evidence;
        Ok(result)
    }
}

#[cfg(test)]
mod depth_tests {
    use super::*;
    #[test]
    fn skipped_observations_require_a_bound_and_never_claim_an_exact_new_height() {
        let zero_shift = tree::ChangeReport {
            equal_subtrees_skipped: 1,
            ..Default::default()
        };
        assert_eq!(
            target_depth(DepthEvidence::ObservedExact(3), zero_shift).unwrap(),
            DepthEvidence::PreservedUpperBound(3)
        );
        assert_eq!(
            target_depth(
                DepthEvidence::PreservedUpperBound(tree::MAX_DEPTH),
                zero_shift
            )
            .unwrap(),
            DepthEvidence::PreservedUpperBound(tree::MAX_DEPTH)
        );
        assert!(target_depth(DepthEvidence::Unknown, zero_shift).is_err());
        let positive = tree::ChangeReport {
            max_positive_skipped_depth_shift: 1,
            ..zero_shift
        };
        assert!(
            target_depth(
                DepthEvidence::PreservedUpperBound(tree::MAX_DEPTH),
                positive
            )
            .is_err()
        );
        assert_eq!(
            target_depth(DepthEvidence::ObservedExact(3), positive).unwrap(),
            DepthEvidence::PreservedUpperBound(4)
        );
    }
    #[test]
    fn fully_loaded_target_can_establish_an_exact_observation_without_old_height() {
        let loaded = tree::ChangeReport {
            max_loaded_after_depth: Some(2),
            ..Default::default()
        };
        assert_eq!(
            target_depth(DepthEvidence::Unknown, loaded).unwrap(),
            DepthEvidence::ObservedExact(2)
        );
        assert!(target_depth(DepthEvidence::Unknown, tree::ChangeReport::default()).is_err());
    }
}
