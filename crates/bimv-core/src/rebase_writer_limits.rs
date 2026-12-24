// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Preallocation sizing and shared work bounds for one guarded native call.
//!
//! This is logical retained-buffer/work accounting. Caller inputs, allocator
//! overhead, stacks, native caches, blocked I/O and process RSS are excluded.
//! Reserve before copying; drop owned buffers before releasing their charge.
use crate::{
    CommitRequest, ElementId, Error, Limits, MaintenanceLimits, RebaseAuditLimits,
    RebaseAuditReport, Result,
    rebase_audit_limits::Budget,
    rebase_data::{self, RebaseDecision, RebasePlan},
    ref_event::RefOnto,
};
use std::{cell::RefCell, mem::size_of, rc::Rc, time::Instant};

/// Clones share ONE counter set and original operation clock. Temporary
/// predictors must drop their clones before finish, which runs before commit.
#[derive(Clone)]
pub(crate) struct WriterBudget {
    budget: Rc<RefCell<Budget>>,
    typed: RebaseAuditLimits,
    started: Instant,
}
impl WriterBudget {
    pub(crate) fn new(limits: MaintenanceLimits, start: Instant) -> Result<Self> {
        let mut typed = limits.rebase_audit;
        typed.max_duration = typed.max_duration.min(limits.max_duration);
        let result = Self {
            budget: Rc::new(RefCell::new(Budget::new_at(typed, start))),
            typed,
            started: start,
        };
        result.checkpoint()?;
        Ok(result)
    }
    pub(crate) fn shared_budget(&self) -> Rc<RefCell<Budget>> {
        self.budget.clone()
    }
    pub(crate) fn typed_limits(&self) -> RebaseAuditLimits {
        self.typed
    }
    pub(crate) fn started(&self) -> Instant {
        self.started
    }
    pub(crate) fn reserve(&self, bytes: u64) -> Result<()> {
        self.budget.borrow_mut().reserve_scratch(bytes)
    }
    pub(crate) fn release(&self, bytes: u64) -> Result<()> {
        self.budget.borrow_mut().release_scratch(bytes)
    }
    /// Use fetch(0) BEFORE a possibly missing native lookup, then charge accepted
    /// borrowed bytes with immutable_bytes. A known size may be combined here.
    pub(crate) fn fetch(&self, bytes: u64) -> Result<()> {
        let mut budget = self.budget.borrow_mut();
        budget.fetch()?;
        budget.immutable_bytes(bytes)
    }
    pub(crate) fn immutable_bytes(&self, bytes: u64) -> Result<()> {
        self.budget.borrow_mut().immutable_bytes(bytes)
    }
    pub(crate) fn workspace_revision(&self) -> Result<()> {
        self.budget.borrow_mut().workspace_revision()
    }
    pub(crate) fn rows(&self, count: u64) -> Result<()> {
        self.budget.borrow_mut().rows(count)
    }
    pub(crate) fn delta_work(&self, count: u64) -> Result<()> {
        self.budget.borrow_mut().deltas(count)
    }
    pub(crate) fn model_edges(&self, count: u64) -> Result<()> {
        self.budget.borrow_mut().model_edges(count)
    }
    pub(crate) fn retain_decision(&self, bytes: u64) -> Result<()> {
        self.budget.borrow_mut().retain_decision(bytes)
    }
    #[cfg(test)]
    pub(crate) fn release_decision(&self, bytes: u64) -> Result<()> {
        self.budget.borrow_mut().release_decision(bytes)
    }
    pub(crate) fn checkpoint(&self) -> Result<()> {
        self.budget.borrow().remaining_duration().map(|_| ())
    }
    /// Final fallible quota/deadline check BEFORE the authoritative commit. No
    /// helper clone may survive this point; a public report is never authority.
    pub(crate) fn finish(self) -> Result<RebaseAuditReport> {
        Rc::try_unwrap(self.budget)
            .map_err(|_| Error::Integrity("native writer budget still has helper owners".into()))?
            .into_inner()
            .finish()
    }
}
fn amount(value: usize) -> Result<u64> {
    u64::try_from(value).map_err(|_| Error::Limit("native writer size"))
}
fn add(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b).ok_or(Error::Limit("native writer size"))
}
fn multiply(a: u64, b: u64) -> Result<u64> {
    a.checked_mul(b).ok_or(Error::Limit("native writer size"))
}

/// Exact ordinary-v1 encoded length, without allocating or copying values.
/// Validates branch/message/count/value/aggregate size bounds. It deliberately
/// does NOT certify unique elements: the canonical encoder checks duplicates
/// after the caller reserves request_encoder_scratch for its key/order storage.
pub(crate) fn request_encoded_len(request: &CommitRequest, limits: Limits) -> Result<u64> {
    if limits.max_message_bytes > 4096 {
        return Err(Error::Invalid(
            "message limit exceeds profile maximum".into(),
        ));
    }
    crate::draft::branch_name(&request.branch)?;
    if request.changes.is_empty() {
        return Err(Error::Invalid("empty changeset".into()));
    }
    if request.changes.len() > limits.max_changes {
        return Err(Error::Limit("changes per commit"));
    }
    if request.message.len() > limits.max_message_bytes {
        return Err(Error::Limit("message bytes"));
    }
    let mut length = amount(b"bimv/local-draft-request/v1\0".len())?;
    length = add(length, 16 + 16 + 8 + 1 + 8 + 8)?;
    length = add(length, amount(request.branch.len())?)?;
    length = add(length, amount(request.message.len())?)?;
    if request.expected_head.is_some() {
        length = add(length, 32)?;
    }
    // Enforce representability even on a wider pointer platform.
    amount(request.changes.len())?;
    let mut values = 0usize;
    for change in &request.changes {
        length = add(length, 16 + 1 + 1)?;
        if change.expected.is_some() {
            length = add(length, 32)?;
        }
        if let Some(value) = &change.value {
            if value.len() > limits.max_value_bytes {
                return Err(Error::Limit("element value bytes"));
            }
            values = values
                .checked_add(value.len())
                .ok_or(Error::Limit("changeset bytes"))?;
            length = add(length, add(8, amount(value.len())?)?)?;
        }
    }
    if values > limits.max_commit_bytes {
        return Err(Error::Limit("changeset bytes"));
    }
    Ok(length)
}
/// Encoded bytes plus logical duplicate-key and ordering scratch. BTree-node
/// and allocator overhead remain outside this explicitly logical reservation.
pub(crate) fn request_encoder_scratch(request: &CommitRequest, limits: Limits) -> Result<u64> {
    add(
        request_encoded_len(request, limits)?,
        multiply(
            amount(request.changes.len())?,
            amount(size_of::<ElementId>() + size_of::<&crate::Change>())?,
        )?,
    )
}
/// Exact canonical PLAN bytes after allocation-free borrowed profile validation.
pub(crate) fn plan_encoded_len(plan: &RebasePlan) -> Result<u64> {
    plan.validate()?;
    let mut length = 6 + 16 + 16 + 2 + 4 + 4 + 1 + 64 + 1 + 32 + 4 + 32;
    for name in [
        &plan.source,
        &plan.candidate,
        &plan.archive,
        &plan.workspace,
    ] {
        length = add(length, add(1, amount(name.len())?)?)?;
    }
    if let RefOnto::ObservedHead { branch, .. } = &plan.onto {
        length = add(length, add(1, amount(branch.len())?)?)?;
    }
    length = add(length, multiply(amount(plan.sources.len())?, 32)?)?;
    if length > amount(rebase_data::MAX_PLAN_BYTES)? {
        return Err(Error::Limit("rebase plan bytes"));
    }
    Ok(length)
}
/// Exact canonical DECISION frame plus opaque payload, with no payload clone.
pub(crate) fn decision_encoded_len(decision: &RebaseDecision) -> Result<u64> {
    decision.validate()?;
    add(304, amount(decision.payload.len())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Change, ContentId, ProjectId, RebaseOperationId, TransactionId,
        rebase_data::{RebaseMode, RebaseStepContext},
    };
    use std::time::Duration;
    fn request() -> CommitRequest {
        CommitRequest {
            branch: "work".into(),
            transaction: TransactionId::from_bytes([1; 16]),
            expected_head: None,
            changes: vec![Change {
                element: ElementId::from_bytes([2; 16]),
                expected: None,
                value: Some(b"abc".to_vec()),
            }],
            message: "m".into(),
        }
    }
    fn limits() -> MaintenanceLimits {
        MaintenanceLimits {
            rebase_audit: crate::RebaseAuditLimits {
                max_immutable_fetches: 2,
                max_immutable_bytes: 6,
                max_row_work: 4,
                max_delta_work: 5,
                max_model_edges: 2,
                max_scratch_bytes: 7,
                max_decision_bytes: 5,
                ..crate::RebaseAuditLimits::default()
            },
            ..MaintenanceLimits::default()
        }
    }
    #[test]
    fn shared_helpers_charge_one_budget_and_preserve_serial_peaks() {
        let budget = WriterBudget::new(limits(), Instant::now()).unwrap();
        let helper = budget.clone();
        budget.reserve(3).unwrap();
        helper.reserve(4).unwrap();
        assert!(helper.reserve(1).is_err());
        helper.release(4).unwrap();
        budget.release(3).unwrap();
        budget.fetch(2).unwrap();
        helper.fetch(0).unwrap();
        helper.immutable_bytes(4).unwrap();
        assert!(budget.fetch(0).is_err());
        budget.rows(1).unwrap();
        helper.rows(3).unwrap();
        assert!(budget.rows(1).is_err());
        budget.delta_work(5).unwrap();
        assert!(helper.delta_work(1).is_err());
        helper.model_edges(2).unwrap();
        assert!(budget.model_edges(1).is_err());
        budget.retain_decision(2).unwrap();
        helper.retain_decision(3).unwrap();
        assert!(helper.retain_decision(1).is_err());
        helper.release_decision(3).unwrap();
        budget.release_decision(2).unwrap();
        drop(helper);
        let report = budget.finish().unwrap();
        assert_eq!(
            (
                report.immutable_fetches,
                report.immutable_bytes,
                report.row_work,
                report.delta_work,
                report.model_edges
            ),
            (2, 6, 4, 5, 2)
        );
        assert_eq!(
            (report.peak_scratch_bytes, report.peak_decision_bytes),
            (7, 5)
        );
    }
    #[test]
    fn helper_owners_must_drop_before_final_precommit_check() {
        let budget = WriterBudget::new(limits(), Instant::now()).unwrap();
        let helper = budget.clone();
        assert!(matches!(budget.finish(), Err(Error::Integrity(_))));
        drop(helper);
    }
    #[test]
    fn original_expired_clock_and_tighter_maintenance_duration_are_not_reset() {
        let mut limits = limits();
        limits.rebase_audit.max_duration = Duration::from_secs(10);
        limits.max_duration = Duration::from_secs(1);
        let start = Instant::now().checked_sub(Duration::from_secs(2)).unwrap();
        assert!(matches!(
            WriterBudget::new(limits, start),
            Err(Error::Limit(_))
        ));
        limits.max_duration = Duration::from_secs(10);
        limits.rebase_audit.max_duration = Duration::ZERO;
        assert!(matches!(
            WriterBudget::new(limits, Instant::now()),
            Err(Error::Limit(_))
        ));
    }
    #[test]
    fn ordinary_lengths_distinguish_absence_empty_and_present_values() {
        let project = ProjectId::from_bytes([3; 16]);
        let mut request = request();
        assert_eq!(
            request_encoded_len(&request, Limits::default()).unwrap(),
            119
        );
        assert_eq!(
            crate::draft::request_bytes(project, &request, Limits::default())
                .unwrap()
                .len(),
            119
        );
        request.expected_head = Some(ContentId::from_bytes([4; 32]));
        assert_eq!(
            request_encoded_len(&request, Limits::default()).unwrap(),
            151
        );
        request.changes[0].value = Some(vec![]);
        assert_eq!(
            request_encoded_len(&request, Limits::default()).unwrap(),
            148
        );
        request.changes[0].value = None;
        assert_eq!(
            request_encoded_len(&request, Limits::default()).unwrap(),
            140
        );
        request.changes[0].expected = Some(ContentId::from_bytes([5; 32]));
        assert_eq!(
            request_encoded_len(&request, Limits::default()).unwrap(),
            172
        );
        assert_eq!(
            request_encoder_scratch(&request, Limits::default()).unwrap(),
            172 + (size_of::<ElementId>() + size_of::<&Change>()) as u64
        );
    }
    #[test]
    fn sizing_refuses_input_caps_but_does_not_claim_duplicate_validation() {
        let request = request();
        for limits in [
            Limits {
                max_changes: 0,
                ..Limits::default()
            },
            Limits {
                max_value_bytes: 2,
                ..Limits::default()
            },
            Limits {
                max_commit_bytes: 2,
                ..Limits::default()
            },
            Limits {
                max_message_bytes: 0,
                ..Limits::default()
            },
        ] {
            assert!(matches!(
                request_encoded_len(&request, limits),
                Err(Error::Limit(_))
            ));
        }
        let mut duplicates = request;
        duplicates.changes.push(duplicates.changes[0].clone());
        assert!(request_encoded_len(&duplicates, Limits::default()).is_ok());
        assert!(
            crate::draft::request_bytes(
                ProjectId::from_bytes([3; 16]),
                &duplicates,
                Limits::default()
            )
            .is_err()
        );
    }
    #[test]
    fn plan_and_decision_exact_lengths_match_independent_fixed_widths() {
        let project = ProjectId::from_bytes([1; 16]);
        let operation = RebaseOperationId::from_bytes([2; 16]);
        let boundary = ContentId::from_bytes([3; 32]);
        let original = ContentId::from_bytes([4; 32]);
        let mut plan = RebasePlan {
            project,
            operation,
            adapter_profile: 1,
            native_codec: 2,
            projection: 1,
            replay_mode: RebaseMode::LinearSource,
            source: "source".into(),
            original_tip: original,
            boundary,
            onto: RefOnto::PinnedRevision { revision: boundary },
            candidate: "candidate".into(),
            archive: "archive".into(),
            workspace: "workspace".into(),
            sources: vec![original],
            selected_range_commitment: rebase_data::range_commitment(
                project,
                operation,
                boundary,
                &[original],
            )
            .unwrap(),
        };
        assert_eq!(plan_encoded_len(&plan).unwrap(), 249);
        assert_eq!(plan.canonical_bytes().unwrap().len(), 249);
        plan.onto = RefOnto::ObservedHead {
            branch: "onto".into(),
            revision: boundary,
        };
        assert_eq!(plan_encoded_len(&plan).unwrap(), 254);
        let decision = RebaseDecision {
            context: RebaseStepContext {
                project,
                operation,
                plan: plan.id().unwrap(),
                selected_range_commitment: plan.selected_range_commitment,
                index: 0,
                original,
                original_parent: boundary,
                mapped_parent: boundary,
                workspace_predecessor: ContentId::from_bytes([5; 32]),
                old_delta_commitment: ContentId::from_bytes([6; 32]),
                adapter_context_commitment: ContentId::from_bytes([7; 32]),
            },
            decision_profile: 1,
            payload: b"abc".to_vec(),
        };
        assert_eq!(decision_encoded_len(&decision).unwrap(), 307);
        assert_eq!(decision.canonical_bytes().unwrap().len(), 307);
    }
}
