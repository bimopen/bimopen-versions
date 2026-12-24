// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Aggregate bounds for one complete retained rebase/event typed audit.
//!
//! These counters cover typed-audit reads and work, not the separately reported
//! complete selected-model closure inspection. One budget must be shared across
//! every workspace step and event in the audit. Logical retention peaks exclude
//! allocator overhead, caller inputs, native caches and operating-system I/O.
use crate::{Error, Result};
use serde::Serialize;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct RebaseAuditLimits {
    /// Immutable object fetch attempts, including repeated or failed fetches.
    pub max_immutable_fetches: u64,
    /// Accepted encoded object bytes, charged before copying or decoding.
    pub max_immutable_bytes: u64,
    /// Workspace revision visits, including any repeated visits.
    pub max_workspace_revisions: u64,
    pub max_row_work: u64,
    pub max_delta_work: u64,
    /// Directed revision-parent visits, including workspace parents; not unique edges.
    pub max_model_edges: u64,
    /// Concurrent logical scratch, excluding separately charged decisions.
    pub max_scratch_bytes: u64,
    /// Concurrent retained opaque decision bytes, separate from scratch.
    pub max_decision_bytes: u64,
    /// Cooperative wall-clock allowance, including any selected-closure pass.
    pub max_duration: Duration,
}
impl Default for RebaseAuditLimits {
    fn default() -> Self {
        Self {
            max_immutable_fetches: 100_000,
            max_immutable_bytes: 512 << 20,
            max_workspace_revisions: 10_000,
            max_row_work: 1_000_000,
            max_delta_work: 1_000_000,
            max_model_edges: 800_000,
            max_scratch_bytes: 64 << 20,
            max_decision_bytes: 16 << 20,
            max_duration: Duration::from_secs(30),
        }
    }
}

/// Diagnostic observations, not ownership, native validity or audit authority.
/// A snapshot obtained during traversal is provisional until the whole audit
/// and its separate model-closure check both complete successfully.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RebaseAuditReport {
    pub immutable_fetches: u64,
    pub immutable_bytes: u64,
    pub workspace_revisions: u64,
    pub row_work: u64,
    pub delta_work: u64,
    pub model_edges: u64,
    pub peak_scratch_bytes: u64,
    pub peak_decision_bytes: u64,
}

pub(crate) struct Budget {
    limits: RebaseAuditLimits,
    started: Instant,
    report: RebaseAuditReport,
    scratch_bytes: u64,
    decision_bytes: u64,
}
fn checked_charge(current: u64, count: u64, maximum: u64, label: &'static str) -> Result<u64> {
    current
        .checked_add(count)
        .filter(|value| *value <= maximum)
        .ok_or(Error::Limit(label))
}
impl Budget {
    /// Construct exactly once at the start of an audit, not once per step.
    #[cfg(test)]
    pub(crate) fn new(limits: RebaseAuditLimits) -> Self {
        Self::new_at(limits, Instant::now())
    }
    /// Keep one caller-owned clock across typed inspection and its closure pass.
    pub(crate) fn new_at(limits: RebaseAuditLimits, started: Instant) -> Self {
        Self {
            limits,
            started,
            report: RebaseAuditReport::default(),
            scratch_bytes: 0,
            decision_bytes: 0,
        }
    }
    /// Shrink a separate closure allowance to this remaining wall-clock budget.
    /// This cannot interrupt a blocking provider or operating-system operation.
    pub(crate) fn remaining_duration(&self) -> Result<Duration> {
        self.limits
            .max_duration
            .checked_sub(self.started.elapsed())
            .filter(|duration| !duration.is_zero())
            .ok_or(Error::Limit("rebase audit duration"))
    }
    fn deadline(&self) -> Result<()> {
        self.remaining_duration().map(|_| ())
    }
    /// Charge before the provider fetch, even when the lookup may be missing.
    pub(crate) fn fetch(&mut self) -> Result<()> {
        self.deadline()?;
        self.report.immutable_fetches = checked_charge(
            self.report.immutable_fetches,
            1,
            self.limits.max_immutable_fetches,
            "rebase audit immutable fetches",
        )?;
        Ok(())
    }
    /// Charge the borrowed encoded bytes before retaining/decoding them. The
    /// provider's own allocation/I/O bound remains a separate responsibility.
    pub(crate) fn immutable_bytes(&mut self, count: u64) -> Result<()> {
        self.deadline()?;
        self.report.immutable_bytes = checked_charge(
            self.report.immutable_bytes,
            count,
            self.limits.max_immutable_bytes,
            "rebase audit immutable bytes",
        )?;
        Ok(())
    }
    pub(crate) fn workspace_revision(&mut self) -> Result<()> {
        self.deadline()?;
        self.report.workspace_revisions = checked_charge(
            self.report.workspace_revisions,
            1,
            self.limits.max_workspace_revisions,
            "rebase audit workspace revisions",
        )?;
        Ok(())
    }
    pub(crate) fn rows(&mut self, count: u64) -> Result<()> {
        self.deadline()?;
        self.report.row_work = checked_charge(
            self.report.row_work,
            count,
            self.limits.max_row_work,
            "rebase audit row work",
        )?;
        Ok(())
    }
    pub(crate) fn deltas(&mut self, count: u64) -> Result<()> {
        self.deadline()?;
        self.report.delta_work = checked_charge(
            self.report.delta_work,
            count,
            self.limits.max_delta_work,
            "rebase audit delta work",
        )?;
        Ok(())
    }
    pub(crate) fn model_edges(&mut self, count: u64) -> Result<()> {
        self.deadline()?;
        self.report.model_edges = checked_charge(
            self.report.model_edges,
            count,
            self.limits.max_model_edges,
            "rebase audit model edges",
        )?;
        Ok(())
    }
    /// Reserve before checked try-reserve/copy by the caller. A reservation is
    /// logical accounting, not an allocation or an RSS guarantee.
    pub(crate) fn reserve_scratch(&mut self, count: u64) -> Result<()> {
        self.deadline()?;
        let next = checked_charge(
            self.scratch_bytes,
            count,
            self.limits.max_scratch_bytes,
            "rebase audit scratch bytes",
        )?;
        self.scratch_bytes = next;
        self.report.peak_scratch_bytes = self.report.peak_scratch_bytes.max(next);
        Ok(())
    }
    /// Cleanup remains possible after the cooperative deadline expires.
    pub(crate) fn release_scratch(&mut self, count: u64) -> Result<()> {
        self.scratch_bytes = self
            .scratch_bytes
            .checked_sub(count)
            .ok_or_else(|| Error::Integrity("rebase audit scratch reservation underflow".into()))?;
        Ok(())
    }
    pub(crate) fn retain_decision(&mut self, count: u64) -> Result<()> {
        self.deadline()?;
        let next = checked_charge(
            self.decision_bytes,
            count,
            self.limits.max_decision_bytes,
            "rebase audit decision bytes",
        )?;
        self.decision_bytes = next;
        self.report.peak_decision_bytes = self.report.peak_decision_bytes.max(next);
        Ok(())
    }
    pub(crate) fn release_decision(&mut self, count: u64) -> Result<()> {
        self.decision_bytes = self.decision_bytes.checked_sub(count).ok_or_else(|| {
            Error::Integrity("rebase audit decision reservation underflow".into())
        })?;
        Ok(())
    }
    pub(crate) fn report(&self) -> RebaseAuditReport {
        self.report
    }
    pub(crate) fn finish(self) -> Result<RebaseAuditReport> {
        self.deadline()?;
        Ok(self.report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one() -> RebaseAuditLimits {
        RebaseAuditLimits {
            max_immutable_fetches: 1,
            max_immutable_bytes: 1,
            max_workspace_revisions: 1,
            max_row_work: 1,
            max_delta_work: 1,
            max_model_edges: 1,
            max_scratch_bytes: 1,
            max_decision_bytes: 1,
            max_duration: Duration::from_secs(3600),
        }
    }
    #[test]
    fn exact_caps_pass_and_each_next_unit_refuses_without_advancing_report() {
        let mut budget = Budget::new(one());
        budget.fetch().unwrap();
        budget.immutable_bytes(1).unwrap();
        budget.workspace_revision().unwrap();
        budget.rows(1).unwrap();
        budget.deltas(1).unwrap();
        budget.model_edges(1).unwrap();
        budget.reserve_scratch(1).unwrap();
        budget.retain_decision(1).unwrap();
        let exact = budget.report();
        assert_eq!(exact.immutable_fetches, 1);
        assert_eq!(exact.peak_scratch_bytes, 1);
        assert_eq!(exact.peak_decision_bytes, 1);
        for result in [
            budget.fetch(),
            budget.immutable_bytes(1),
            budget.workspace_revision(),
            budget.rows(1),
            budget.deltas(1),
            budget.model_edges(1),
            budget.reserve_scratch(1),
            budget.retain_decision(1),
        ] {
            assert!(matches!(result, Err(Error::Limit(_))));
        }
        assert_eq!(budget.report(), exact);
        assert_eq!(budget.finish().unwrap(), exact);
    }
    #[test]
    fn one_budget_counts_every_step_and_repeated_fetch_without_reset() {
        let mut limits = one();
        limits.max_immutable_fetches = 6;
        limits.max_immutable_bytes = 192;
        limits.max_workspace_revisions = 3;
        limits.max_row_work = 6;
        limits.max_delta_work = 9;
        limits.max_model_edges = 12;
        let mut budget = Budget::new(limits);
        for _ in 0..3 {
            budget.workspace_revision().unwrap();
            for _ in 0..2 {
                budget.fetch().unwrap();
                budget.immutable_bytes(32).unwrap();
            }
            budget.rows(2).unwrap();
            budget.deltas(3).unwrap();
            budget.model_edges(4).unwrap();
        }
        assert!(budget.workspace_revision().is_err());
        assert!(budget.fetch().is_err());
        assert!(budget.rows(1).is_err());
        assert!(budget.deltas(1).is_err());
        assert!(budget.model_edges(1).is_err());
        let report = budget.finish().unwrap();
        assert_eq!(report.immutable_fetches, 6);
        assert_eq!(report.immutable_bytes, 192);
        assert_eq!(report.workspace_revisions, 3);
        assert_eq!(report.row_work, 6);
        assert_eq!(report.delta_work, 9);
        assert_eq!(report.model_edges, 12);
    }
    #[test]
    fn retention_reuse_releases_current_usage_but_preserves_exact_peaks() {
        let mut limits = one();
        limits.max_scratch_bytes = 5;
        limits.max_decision_bytes = 4;
        let mut budget = Budget::new(limits);
        budget.reserve_scratch(3).unwrap();
        budget.reserve_scratch(2).unwrap();
        assert!(budget.reserve_scratch(1).is_err());
        budget.release_scratch(3).unwrap();
        budget.reserve_scratch(3).unwrap();
        budget.retain_decision(4).unwrap();
        budget.release_decision(2).unwrap();
        budget.retain_decision(2).unwrap();
        assert!(budget.retain_decision(1).is_err());
        assert!(matches!(
            budget.release_scratch(6),
            Err(Error::Integrity(_))
        ));
        assert!(matches!(
            budget.release_decision(5),
            Err(Error::Integrity(_))
        ));
        assert_eq!(budget.scratch_bytes, 5);
        assert_eq!(budget.decision_bytes, 4);
        budget.release_scratch(5).unwrap();
        budget.release_decision(4).unwrap();
        let report = budget.finish().unwrap();
        assert_eq!(report.peak_scratch_bytes, 5);
        assert_eq!(report.peak_decision_bytes, 4);
    }
    #[test]
    fn checked_overflow_never_wraps_or_changes_an_admitted_total() {
        let mut limits = one();
        limits.max_immutable_bytes = u64::MAX;
        limits.max_row_work = u64::MAX;
        limits.max_delta_work = u64::MAX;
        limits.max_model_edges = u64::MAX;
        limits.max_scratch_bytes = u64::MAX;
        limits.max_decision_bytes = u64::MAX;
        let mut budget = Budget::new(limits);
        budget.immutable_bytes(u64::MAX).unwrap();
        budget.rows(u64::MAX).unwrap();
        budget.deltas(u64::MAX).unwrap();
        budget.model_edges(u64::MAX).unwrap();
        budget.reserve_scratch(u64::MAX).unwrap();
        budget.retain_decision(u64::MAX).unwrap();
        let before = budget.report();
        assert!(budget.immutable_bytes(1).is_err());
        assert!(budget.rows(1).is_err());
        assert!(budget.deltas(1).is_err());
        assert!(budget.model_edges(1).is_err());
        assert!(budget.reserve_scratch(1).is_err());
        assert!(budget.retain_decision(1).is_err());
        assert_eq!(budget.report(), before);
    }
    #[test]
    fn zero_resource_caps_allow_no_work_and_refuse_the_first_nonzero_charge() {
        let limits = RebaseAuditLimits {
            max_immutable_fetches: 0,
            max_immutable_bytes: 0,
            max_workspace_revisions: 0,
            max_row_work: 0,
            max_delta_work: 0,
            max_model_edges: 0,
            max_scratch_bytes: 0,
            max_decision_bytes: 0,
            max_duration: Duration::from_secs(3600),
        };
        let mut budget = Budget::new(limits);
        budget.immutable_bytes(0).unwrap();
        budget.rows(0).unwrap();
        budget.deltas(0).unwrap();
        budget.model_edges(0).unwrap();
        budget.reserve_scratch(0).unwrap();
        budget.retain_decision(0).unwrap();
        assert!(budget.fetch().is_err());
        assert!(budget.workspace_revision().is_err());
        assert!(budget.immutable_bytes(1).is_err());
        assert!(budget.rows(1).is_err());
        assert!(budget.deltas(1).is_err());
        assert!(budget.model_edges(1).is_err());
        assert!(budget.reserve_scratch(1).is_err());
        assert!(budget.retain_decision(1).is_err());
        assert_eq!(budget.finish().unwrap(), RebaseAuditReport::default());
    }
    #[test]
    fn zero_duration_refuses_every_charge_and_completion_without_sleeping() {
        let mut limits = one();
        limits.max_duration = Duration::ZERO;
        let mut budget = Budget::new(limits);
        assert!(budget.remaining_duration().is_err());
        assert!(budget.fetch().is_err());
        assert!(budget.immutable_bytes(0).is_err());
        assert!(budget.workspace_revision().is_err());
        assert!(budget.rows(0).is_err());
        assert!(budget.deltas(0).is_err());
        assert!(budget.model_edges(0).is_err());
        assert!(budget.reserve_scratch(0).is_err());
        assert!(budget.retain_decision(0).is_err());
        assert_eq!(budget.report(), RebaseAuditReport::default());
        assert!(budget.finish().is_err());
    }
    #[test]
    fn remaining_allowance_cannot_exceed_original_and_cleanup_is_deadline_independent() {
        let limits = one();
        let mut budget = Budget::new(limits);
        budget.reserve_scratch(1).unwrap();
        budget.retain_decision(1).unwrap();
        assert!(budget.remaining_duration().unwrap() <= limits.max_duration);
        // Simulate the deadline reaching zero without any sleep or scheduling
        // dependence; cleanup cannot mask the original duration failure.
        budget.limits.max_duration = Duration::ZERO;
        assert!(budget.remaining_duration().is_err());
        budget.release_scratch(1).unwrap();
        budget.release_decision(1).unwrap();
        assert_eq!(budget.scratch_bytes, 0);
        assert_eq!(budget.decision_bytes, 0);
        assert!(budget.finish().is_err());
    }
    #[test]
    fn caller_owned_expired_start_is_never_reset_by_an_audit() {
        let limits = RebaseAuditLimits {
            max_duration: Duration::from_secs(1),
            ..RebaseAuditLimits::default()
        };
        let start = Instant::now().checked_sub(Duration::from_secs(2)).unwrap();
        let mut budget = Budget::new_at(limits, start);
        assert!(matches!(budget.remaining_duration(), Err(Error::Limit(_))));
        assert!(matches!(budget.fetch(), Err(Error::Limit(_))));
        assert_eq!(budget.report(), RebaseAuditReport::default());
        assert!(matches!(budget.finish(), Err(Error::Limit(_))));
    }
}
