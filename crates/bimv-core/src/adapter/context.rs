// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cooperative, caller-clock accounting shared by an entire adapter operation.
use super::RecordAddressRef;
use crate::{Error, Result};
use std::{cell::Cell, sync::Arc, time::Duration};

pub(super) const CANCELLED: &str = "adapter operation cancelled";
pub(super) const CLOCK_MOVED_BACKWARDS: &str = "adapter clock moved backwards";

/// The caller supplies a monotonic clock, including on platforms without a
/// native monotonic runtime. A clock moving backwards refuses the operation.
pub trait Clock {
    fn now(&self) -> Duration;
}
pub trait Cancellation {
    fn is_cancelled(&self) -> bool;
}
#[derive(Debug, Default)]
pub struct NeverCancelled;
impl Cancellation for NeverCancelled {
    fn is_cancelled(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperationLimits {
    pub max_name_bytes: usize,
    pub max_lineage_bytes: usize,
    pub max_metadata_bytes: usize,
    pub max_namespace_bytes: usize,
    pub max_key_bytes: usize,
    pub max_value_bytes: usize,
    pub max_records: usize,
    /// Cumulative namespace, key and value bytes examined, including rereads.
    pub max_record_bytes: usize,
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub max_edges: usize,
    pub max_work: usize,
    pub max_staging_bytes: usize,
    pub max_duration: Duration,
}
impl Default for OperationLimits {
    fn default() -> Self {
        Self {
            max_name_bytes: 128,
            max_lineage_bytes: 4096,
            max_metadata_bytes: 1024 * 1024,
            max_namespace_bytes: 64,
            max_key_bytes: 4096,
            max_value_bytes: 64 * 1024 * 1024,
            max_records: 1_000_000,
            max_record_bytes: 512 * 1024 * 1024,
            max_input_bytes: 1024 * 1024 * 1024,
            max_output_bytes: 1024 * 1024 * 1024,
            max_edges: 4_000_000,
            max_work: 50_000_000,
            max_staging_bytes: 256 * 1024 * 1024,
            max_duration: Duration::from_secs(30),
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OperationWork {
    pub input_bytes: usize,
    pub output_bytes: usize,
    pub metadata_bytes: usize,
    pub records: usize,
    pub record_bytes: usize,
    pub namespace_bytes: usize,
    pub key_bytes: usize,
    pub value_bytes: usize,
    pub edges: usize,
    pub work: usize,
    pub staging_bytes: usize,
    pub peak_staging_bytes: usize,
}
/// Identity of an accounting scope, not a validation or publication proof.
/// A collector can retain this small handle and refuse callbacks supplied with
/// an unrelated fresh context. Cloning it never clones or resets counters.
#[derive(Clone, Debug)]
pub struct OperationScope(Arc<()>);

pub struct OperationContext<'a> {
    limits: OperationLimits,
    work: OperationWork,
    clock: &'a dyn Clock,
    cancellation: &'a dyn Cancellation,
    start: Duration,
    last: Cell<Duration>,
    scope: OperationScope,
}
fn charged(current: usize, amount: usize, maximum: usize, name: &'static str) -> Result<usize> {
    current
        .checked_add(amount)
        .filter(|&n| n <= maximum)
        .ok_or(Error::Limit(name))
}
impl<'a> OperationContext<'a> {
    pub fn new(
        limits: OperationLimits,
        clock: &'a dyn Clock,
        cancellation: &'a dyn Cancellation,
    ) -> Result<Self> {
        let start = clock.now();
        let result = Self {
            limits,
            work: OperationWork::default(),
            clock,
            cancellation,
            start,
            last: Cell::new(start),
            scope: OperationScope(Arc::new(())),
        };
        result.check()?;
        Ok(result)
    }
    pub fn limits(&self) -> OperationLimits {
        self.limits
    }
    pub fn work(&self) -> OperationWork {
        self.work
    }
    pub fn scope(&self) -> OperationScope {
        self.scope.clone()
    }
    pub fn same_scope(&self, scope: &OperationScope) -> bool {
        Arc::ptr_eq(&self.scope.0, &scope.0)
    }
    pub fn check(&self) -> Result<()> {
        if self.cancellation.is_cancelled() {
            return Err(Error::Invalid(CANCELLED.into()));
        }
        let now = self.clock.now();
        if now < self.last.get() || now < self.start {
            return Err(Error::Invalid(CLOCK_MOVED_BACKWARDS.into()));
        }
        self.last.set(now);
        if now - self.start >= self.limits.max_duration {
            return Err(Error::Limit("adapter duration"));
        }
        Ok(())
    }
    pub fn remaining_duration(&self) -> Result<Duration> {
        self.check()?;
        self.limits
            .max_duration
            .checked_sub(self.last.get() - self.start)
            .ok_or(Error::Limit("adapter duration"))
    }
    pub fn remaining_input_bytes(&self) -> usize {
        self.limits.max_input_bytes - self.work.input_bytes
    }
    pub fn remaining_output_bytes(&self) -> usize {
        self.limits.max_output_bytes - self.work.output_bytes
    }
    pub fn remaining_record_bytes(&self) -> usize {
        self.limits.max_record_bytes - self.work.record_bytes
    }
    pub fn remaining_records(&self) -> usize {
        self.limits.max_records - self.work.records
    }
    pub fn remaining_staging_bytes(&self) -> usize {
        self.limits.max_staging_bytes - self.work.staging_bytes
    }
    pub fn remaining_metadata_bytes(&self) -> usize {
        self.limits.max_metadata_bytes - self.work.metadata_bytes
    }
    pub fn charge_input(&mut self, bytes: usize) -> Result<()> {
        self.check()?;
        self.add_input(bytes)
    }

    pub(super) fn charge_input_work(&mut self, bytes: usize) -> Result<()> {
        self.check()?;
        self.add_input(bytes)?;
        self.add_work(bytes)
    }

    fn add_input(&mut self, bytes: usize) -> Result<()> {
        self.work.input_bytes = charged(
            self.work.input_bytes,
            bytes,
            self.limits.max_input_bytes,
            "adapter input bytes",
        )?;
        Ok(())
    }
    pub fn charge_output(&mut self, bytes: usize) -> Result<()> {
        self.check()?;
        self.work.output_bytes = charged(
            self.work.output_bytes,
            bytes,
            self.limits.max_output_bytes,
            "adapter output bytes",
        )?;
        Ok(())
    }
    pub fn charge_metadata(&mut self, bytes: usize) -> Result<()> {
        self.check()?;
        self.work.metadata_bytes = charged(
            self.work.metadata_bytes,
            bytes,
            self.limits.max_metadata_bytes,
            "adapter metadata bytes",
        )?;
        Ok(())
    }
    pub fn charge_work(&mut self, units: usize) -> Result<()> {
        self.check()?;
        self.add_work(units)
    }

    fn add_work(&mut self, units: usize) -> Result<()> {
        self.work.work = charged(self.work.work, units, self.limits.max_work, "adapter work")?;
        Ok(())
    }
    pub fn charge_edges(&mut self, edges: usize) -> Result<()> {
        self.check()?;
        self.work.edges = charged(
            self.work.edges,
            edges,
            self.limits.max_edges,
            "adapter edges",
        )?;
        Ok(())
    }
    pub fn check_address(&self, address: RecordAddressRef<'_>) -> Result<()> {
        self.check_record_lengths(address.namespace.len(), address.key.len(), 0)
    }
    pub fn check_record_lengths(&self, namespace: usize, key: usize, value: usize) -> Result<()> {
        self.check()?;
        if namespace > self.limits.max_namespace_bytes {
            return Err(Error::Limit("adapter namespace bytes"));
        }
        if key > self.limits.max_key_bytes {
            return Err(Error::Limit("adapter key bytes"));
        }
        if value > self.limits.max_value_bytes {
            return Err(Error::Limit("adapter value bytes"));
        }
        Ok(())
    }
    pub fn charge_record(&mut self, namespace: usize, key: usize, value: usize) -> Result<()> {
        self.check_record_lengths(namespace, key, value)?;
        self.charge_record_totals(1, namespace, key, value)
    }

    // Each record represented in these totals already passed the individual
    // field limits. The native reader also uses this for verified subtrees.
    pub(super) fn charge_record_totals(
        &mut self,
        count: usize,
        namespace: usize,
        key: usize,
        value: usize,
    ) -> Result<()> {
        let bytes = namespace
            .checked_add(key)
            .and_then(|n| n.checked_add(value))
            .ok_or(Error::Limit("adapter record bytes"))?;
        let records = charged(
            self.work.records,
            count,
            self.limits.max_records,
            "adapter records",
        )?;
        let record_bytes = charged(
            self.work.record_bytes,
            bytes,
            self.limits.max_record_bytes,
            "adapter record bytes",
        )?;
        let namespace_bytes = self
            .work
            .namespace_bytes
            .checked_add(namespace)
            .ok_or(Error::Limit("adapter namespace total"))?;
        let key_bytes = self
            .work
            .key_bytes
            .checked_add(key)
            .ok_or(Error::Limit("adapter key total"))?;
        let value_bytes = self
            .work
            .value_bytes
            .checked_add(value)
            .ok_or(Error::Limit("adapter value total"))?;
        self.work.records = records;
        self.work.record_bytes = record_bytes;
        self.work.namespace_bytes = namespace_bytes;
        self.work.key_bytes = key_bytes;
        self.work.value_bytes = value_bytes;
        Ok(())
    }
    pub fn reserve_staging(&mut self, bytes: usize) -> Result<()> {
        self.check()?;
        let current = charged(
            self.work.staging_bytes,
            bytes,
            self.limits.max_staging_bytes,
            "adapter staging bytes",
        )?;
        self.work.staging_bytes = current;
        self.work.peak_staging_bytes = self.work.peak_staging_bytes.max(current);
        Ok(())
    }
    /// Release is allowed after cancellation/deadline, so error cleanup cannot
    /// strand a logical reservation. It does not grant further operation work.
    pub fn release_staging(&mut self, bytes: usize) -> Result<()> {
        self.work.staging_bytes = self
            .work
            .staging_bytes
            .checked_sub(bytes)
            .ok_or_else(|| Error::Invalid("adapter staging release underflow".into()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct TestClock(Cell<Duration>);
    impl Clock for TestClock {
        fn now(&self) -> Duration {
            self.0.get()
        }
    }
    impl Cancellation for Cell<bool> {
        fn is_cancelled(&self) -> bool {
            self.get()
        }
    }
    #[test]
    fn cumulative_exact_limits_and_atomic_record_refusal() {
        let clock = TestClock(Cell::new(Duration::ZERO));
        let cancel = NeverCancelled;
        let limits = OperationLimits {
            max_records: 2,
            max_record_bytes: 6,
            max_input_bytes: 3,
            max_output_bytes: 4,
            max_metadata_bytes: 5,
            max_work: 7,
            max_edges: 2,
            max_staging_bytes: 8,
            ..OperationLimits::default()
        };
        let mut cx = OperationContext::new(limits, &clock, &cancel).unwrap();
        cx.charge_record(1, 1, 1).unwrap();
        cx.charge_record(1, 1, 1).unwrap();
        let accepted = cx.work();
        assert!(cx.charge_record(0, 0, 0).is_err());
        assert_eq!(cx.work(), accepted);
        let mut byte_cx = OperationContext::new(
            OperationLimits {
                max_records: 3,
                max_record_bytes: 5,
                ..limits
            },
            &clock,
            &cancel,
        )
        .unwrap();
        byte_cx.charge_record(1, 1, 1).unwrap();
        let before = byte_cx.work();
        assert!(matches!(
            byte_cx.charge_record(1, 1, 1),
            Err(Error::Limit("adapter record bytes"))
        ));
        assert_eq!(byte_cx.work(), before);
        cx.charge_input(3).unwrap();
        assert!(cx.charge_input(1).is_err());
        cx.charge_output(4).unwrap();
        assert!(cx.charge_output(1).is_err());
        cx.charge_metadata(5).unwrap();
        assert!(cx.charge_metadata(1).is_err());
        cx.charge_work(7).unwrap();
        assert!(cx.charge_work(1).is_err());
        cx.charge_edges(2).unwrap();
        assert!(cx.charge_edges(1).is_err());
        cx.reserve_staging(8).unwrap();
        assert!(cx.reserve_staging(1).is_err());
        cx.release_staging(8).unwrap();
        assert_eq!(cx.work().peak_staging_bytes, 8);
        assert!(cx.release_staging(1).is_err());
        assert_eq!(cx.work().staging_bytes, 0);
    }
    #[test]
    fn field_caps_and_arithmetic_overflow_precede_counter_changes() {
        let clock = TestClock(Cell::new(Duration::ZERO));
        let cancel = NeverCancelled;
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        for sizes in [
            (65, 0, 0),
            (0, 4097, 0),
            (0, 0, 64 * 1024 * 1024 + 1),
            (usize::MAX, 1, 1),
        ] {
            assert!(cx.charge_record(sizes.0, sizes.1, sizes.2).is_err());
            assert_eq!(cx.work(), OperationWork::default());
        }
        assert!(cx.charge_input(usize::MAX).is_err());
        assert_eq!(cx.work().input_bytes, 0);
        let mut overflow = OperationContext::new(
            OperationLimits {
                max_namespace_bytes: usize::MAX,
                max_key_bytes: usize::MAX,
                max_record_bytes: usize::MAX,
                ..OperationLimits::default()
            },
            &clock,
            &cancel,
        )
        .unwrap();
        assert!(matches!(
            overflow.charge_record(usize::MAX, 1, 0),
            Err(Error::Limit("adapter record bytes"))
        ));
        assert_eq!(overflow.work(), OperationWork::default());
    }
    #[test]
    fn original_clock_cancellation_and_scope_are_not_reset() {
        let clock = TestClock(Cell::new(Duration::from_secs(10)));
        let cancel = Cell::new(false);
        let mut cx = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        let scope = cx.scope();
        let other = OperationContext::new(OperationLimits::default(), &clock, &cancel).unwrap();
        assert!(cx.same_scope(&scope));
        assert!(!other.same_scope(&scope));
        cx.reserve_staging(2).unwrap();
        cancel.set(true);
        assert!(cx.charge_work(1).is_err());
        cx.release_staging(2).unwrap();
        cancel.set(false);
        clock.0.set(Duration::from_secs(40));
        assert!(matches!(cx.check(), Err(Error::Limit(_))));
        clock.0.set(Duration::from_secs(39));
        assert!(matches!(cx.check(), Err(Error::Invalid(_))));
    }
}
