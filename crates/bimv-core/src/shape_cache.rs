// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded private intrinsic-shape facts associated with one native handle.
//!
//! Callers must derive facts from exact verified child structure, enforce the
//! valid inherited-tree assumption and recheck native storage health. No cache
//! hit proves fresh readability/closure of skipped objects. Native callers
//! publish staged facts only after their guarded Completed acknowledgment.
use crate::{
    ContentId,
    tree::{ExactHeight, ShapeProofs},
};
use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

pub(crate) const DEFAULT_CAPACITY: usize = 65_536;

type Rank = (ExactHeight, ContentId);
type Index = HashMap<ContentId, ExactHeight>;
type Minimums = BinaryHeap<Reverse<Rank>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Learning {
    Retained,
    NotRetained,
    Disabled,
}
enum Admission {
    Retained,
    NotRetained,
    Conflict,
    Disabled,
}
struct Facts {
    entries: Index,
    minimums: Minimums,
    capacity: usize,
    enabled: bool,
}
impl Facts {
    fn new(capacity: usize) -> Self {
        Self::reserve_with(capacity, |entries, minimums, cap| {
            entries.try_reserve(cap).is_ok() && minimums.try_reserve(cap).is_ok()
        })
    }
    // Private reservation seam permits deterministic allocation-fallback tests,
    // without pretending an actual allocator or host-memory limit was tested.
    fn reserve_with(
        capacity: usize,
        reserve: impl FnOnce(&mut Index, &mut Minimums, usize) -> bool,
    ) -> Self {
        let capacity = capacity.min(DEFAULT_CAPACITY);
        let mut entries = HashMap::new();
        let mut minimums = BinaryHeap::new();
        if !reserve(&mut entries, &mut minimums, capacity) {
            return Self {
                entries: HashMap::new(),
                minimums: BinaryHeap::new(),
                capacity: 0,
                enabled: true,
            };
        }
        Self {
            entries,
            minimums,
            capacity,
            enabled: true,
        }
    }
    fn disable(&mut self) {
        self.enabled = false;
        self.entries.clear();
        self.minimums.clear();
    }
    fn lookup(&self, id: ContentId) -> Option<ExactHeight> {
        self.enabled
            .then(|| self.entries.get(&id).copied())
            .flatten()
    }
    fn admit(&mut self, id: ContentId, height: ExactHeight) -> Admission {
        self.admit_with_reservation(id, height, |entries, _| entries.try_reserve(1).is_ok())
    }
    // Reserve before mutation, including before full-map eviction. Repeated
    // deletion/insertion may exhaust HashMap's tombstone growth allowance even
    // after the initial capacity reservation. Tests inject only this decision.
    fn admit_with_reservation(
        &mut self,
        id: ContentId,
        height: ExactHeight,
        reserve: impl FnOnce(&mut Index, &Minimums) -> bool,
    ) -> Admission {
        if !self.enabled {
            return Admission::Disabled;
        }
        if self.entries.len() != self.minimums.len() || self.entries.len() > self.capacity {
            self.disable();
            return Admission::Conflict;
        }
        if let Some(old) = self.entries.get(&id) {
            if *old == height {
                return Admission::Retained;
            }
            self.disable();
            return Admission::Conflict;
        }
        if self.capacity == 0 {
            return Admission::NotRetained;
        }
        let rank = (height, id);
        let victim = if self.entries.len() == self.capacity {
            let Some(Reverse(minimum)) = self.minimums.peek().copied() else {
                self.disable();
                return Admission::Conflict;
            };
            if rank <= minimum {
                return Admission::NotRetained;
            }
            Some(minimum)
        } else {
            None
        };
        if !reserve(&mut self.entries, &self.minimums) {
            self.disable();
            return Admission::Disabled;
        }
        if let Some(minimum) = victim {
            self.minimums.pop();
            if self.entries.remove(&minimum.1) != Some(minimum.0) {
                self.disable();
                return Admission::Conflict;
            }
        }
        // HashMap growth was fallibly reserved immediately before insertion.
        // The heap was reserved for the entry ceiling and replacement popped
        // its victim first. No duplicate/stale heap entries or recency queue
        // can grow beyond the logical entry ceiling. Reservation may rehash or
        // allocate; the entry ceiling is not a byte/process-memory limit.
        self.entries.insert(id, height);
        self.minimums.push(Reverse(rank));
        Admission::Retained
    }
}

/// Physical NativeDatabase-handle association, never project/global identity.
pub(crate) struct HeightCache {
    facts: Mutex<Facts>,
    capacity: usize,
    disabled: AtomicBool,
    inconsistent: AtomicBool,
}
impl HeightCache {
    pub(crate) fn new(capacity: usize) -> Arc<Self> {
        let facts = Facts::new(capacity);
        Arc::new(Self {
            capacity: facts.capacity,
            facts: Mutex::new(facts),
            disabled: AtomicBool::new(false),
            inconsistent: AtomicBool::new(false),
        })
    }
    fn usable(&self) -> bool {
        !self.disabled.load(Ordering::Acquire)
    }
    fn disable(&self) {
        self.disabled.store(true, Ordering::Release);
    }
    fn mark_inconsistent(&self) {
        self.inconsistent.store(true, Ordering::Release);
        self.disable();
    }
    pub(crate) fn consistent(&self) -> bool {
        !self.inconsistent.load(Ordering::Acquire)
    }
    pub(crate) fn lookup(&self, id: ContentId) -> Option<ExactHeight> {
        if !self.usable() {
            return None;
        }
        match self.facts.lock() {
            Ok(facts) => self.usable().then(|| facts.lookup(id)).flatten(),
            Err(_) => {
                self.disable();
                None
            }
        }
    }
    /// Advisory only. The caller MUST invoke this only after Completed ACK,
    /// outside the native floor lock; it performs no native/file/provider I/O.
    pub(crate) fn publish(self: &Arc<Self>, snapshot: HeightSnapshot) {
        if !Arc::ptr_eq(self, &snapshot.owner) || !self.usable() || !snapshot.facts.enabled {
            return;
        }
        let staged = snapshot.facts;
        let Ok(mut facts) = self.facts.lock() else {
            self.disable();
            return;
        };
        for (id, height) in staged.entries {
            match facts.admit(id, height) {
                Admission::Conflict => {
                    self.mark_inconsistent();
                    return;
                }
                Admission::Disabled => {
                    self.disable();
                    return;
                }
                Admission::Retained | Admission::NotRetained => {}
            }
        }
    }
}

/// Owned only by one NativeWrite; dropping/aborting never publishes its facts.
pub(crate) struct HeightStage {
    owner: Arc<HeightCache>,
    facts: Facts,
}
impl HeightStage {
    pub(crate) fn new(owner: Arc<HeightCache>, capacity: usize) -> Self {
        let facts = Facts::new(capacity.min(owner.capacity));
        Self { owner, facts }
    }
    /// No RefCell or mutex borrow may survive this call into object I/O.
    pub(crate) fn lookup(&self, id: ContentId) -> Option<ExactHeight> {
        if !self.owner.usable() {
            return None;
        }
        self.facts.lookup(id).or_else(|| self.owner.lookup(id))
    }
    /// The caller must prove the CID/height association before offering it.
    /// Disabled/conflict means cold proof fallback, never acceptance by default.
    pub(crate) fn observe(&mut self, id: ContentId, height: ExactHeight) -> Learning {
        if !self.owner.usable() {
            return Learning::Disabled;
        }
        if self.owner.lookup(id).is_some_and(|old| old != height) {
            self.owner.mark_inconsistent();
            self.facts.disable();
            return Learning::Disabled;
        }
        if !self.owner.usable() || !self.facts.enabled {
            return Learning::Disabled;
        }
        match self.facts.admit(id, height) {
            Admission::Retained => Learning::Retained,
            Admission::NotRetained => Learning::NotRetained,
            Admission::Conflict => {
                self.owner.mark_inconsistent();
                Learning::Disabled
            }
            Admission::Disabled => Learning::Disabled,
        }
    }
    pub(crate) fn consistent(&self) -> bool {
        self.owner.consistent()
    }
    /// Consuming extraction, no cloned map/allocation. This token is private,
    /// nonserializable, and publishable only into the exact associated Arc.
    pub(crate) fn into_snapshot(self) -> HeightSnapshot {
        HeightSnapshot {
            owner: self.owner,
            facts: self.facts,
        }
    }
}
pub(crate) struct HeightSnapshot {
    owner: Arc<HeightCache>,
    facts: Facts,
}

/// Short-lived adapter for tree algorithms. Every RefCell/cache borrow ends
/// before returning to the caller's object-provider operations.
pub(crate) struct ShapeContext<'a> {
    stage: &'a RefCell<HeightStage>,
}
impl<'a> ShapeContext<'a> {
    pub(crate) fn new(stage: &'a RefCell<HeightStage>) -> Self {
        Self { stage }
    }
}
impl ShapeProofs for ShapeContext<'_> {
    fn lookup(&mut self, id: ContentId) -> Option<ExactHeight> {
        self.stage
            .try_borrow()
            .ok()
            .and_then(|stage| stage.lookup(id))
    }
    fn remember(&mut self, id: ContentId, height: ExactHeight) {
        if let Ok(mut stage) = self.stage.try_borrow_mut() {
            let _ = stage.observe(id, height);
        }
    }
    fn consistent(&self) -> bool {
        self.stage
            .try_borrow()
            .is_ok_and(|stage| stage.consistent())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree;
    fn id(n: u64) -> ContentId {
        ContentId::hash(&n.to_be_bytes())
    }
    fn height(edges: usize) -> ExactHeight {
        let mut value = ExactHeight::leaf();
        for _ in 0..edges {
            value = ExactHeight::node(Some(value), None).unwrap();
        }
        value
    }
    fn invariant(facts: &Facts) {
        assert_eq!(facts.entries.len(), facts.minimums.len());
        assert!(facts.entries.len() <= facts.capacity);
        for Reverse((height, id)) in &facts.minimums {
            assert_eq!(facts.entries.get(id), Some(height));
        }
    }
    #[test]
    fn exact_height_composition_and_physical_depth_are_separate() {
        let leaf = ExactHeight::leaf();
        assert_eq!(ExactHeight::node(None, None), Some(leaf));
        assert_eq!(
            ExactHeight::node(Some(height(8)), Some(height(3))),
            Some(height(9))
        );
        assert!(height(100).fits_at(156));
        assert!(!height(100).fits_at(157));
        assert!(!leaf.fits_at(usize::MAX));
        assert_eq!(ExactHeight::node(Some(height(tree::MAX_DEPTH)), None), None);
    }
    #[test]
    fn exact_caps_one_over_and_ties_keep_a_single_minimum_heap() {
        let mut facts = Facts::new(3);
        for n in 0..3 {
            assert!(matches!(facts.admit(id(n), height(2)), Admission::Retained));
        }
        let winner = (3..100)
            .find(|n| id(*n) > facts.minimums.peek().unwrap().0.1)
            .unwrap();
        assert!(matches!(
            facts.admit(id(winner), height(2)),
            Admission::Retained
        ));
        invariant(&facts);
        assert_eq!(facts.entries.len(), 3);
        let expected_min = facts
            .entries
            .iter()
            .map(|(id, height)| (*height, *id))
            .min();
        assert_eq!(facts.minimums.peek().map(|r| r.0), expected_min);
        assert!(Facts::new(usize::MAX).capacity <= DEFAULT_CAPACITY);
    }
    #[test]
    fn admission_reservation_failure_happens_before_eviction_and_disables_facts() {
        let mut facts = Facts::new(2);
        facts.admit(id(1), height(1));
        facts.admit(id(2), height(2));
        let before = facts.entries.clone();
        let heap_before = facts.minimums.clone().into_sorted_vec();
        let mut called = false;
        let outcome = facts.admit_with_reservation(id(3), height(3), |entries, minimums| {
            called = true;
            assert_eq!(
                *entries, before,
                "reserve must see all old facts before eviction"
            );
            assert_eq!(
                minimums.clone().into_sorted_vec(),
                heap_before,
                "reserve must see the old heap before eviction"
            );
            false // Simulated reservation failure, not actual allocator exhaustion.
        });
        assert!(called);
        assert!(matches!(outcome, Admission::Disabled));
        assert!(!facts.enabled);
        invariant(&facts);
        assert!(facts.entries.is_empty() && facts.minimums.is_empty());
        assert_eq!(facts.lookup(id(3)), None);
        assert_eq!(
            heap_before.len(),
            2,
            "the original heap contained both old facts"
        );
    }
    #[test]
    fn admission_reservation_is_skipped_for_duplicate_and_declined_rank() {
        let mut facts = Facts::new(1);
        facts.admit(id(1), height(3));
        assert!(matches!(
            facts.admit_with_reservation(id(1), height(3), |_, _| {
                panic!("duplicate must not reserve")
            }),
            Admission::Retained
        ));
        assert!(matches!(
            facts.admit_with_reservation(id(2), height(2), |_, _| {
                panic!("declined rank must not reserve")
            }),
            Admission::NotRetained
        ));
        invariant(&facts);
        assert_eq!(facts.lookup(id(1)), Some(height(3)));
    }
    #[test]
    fn high_left_boundary_survives_many_later_low_right_facts() {
        let mut facts = Facts::new(8);
        facts.admit(id(0), height(30));
        for n in 1..10_000 {
            facts.admit(id(n), height(n as usize % 5));
        }
        facts.admit(id(10_000), height(31));
        invariant(&facts);
        assert_eq!(facts.lookup(id(0)), Some(height(30)));
        assert_eq!(facts.lookup(id(10_000)), Some(height(31)));
    }
    #[test]
    fn repeated_exact_fact_never_accumulates_stale_heap_entries() {
        let mut facts = Facts::new(2);
        for _ in 0..10_000 {
            facts.admit(id(1), height(8));
        }
        invariant(&facts);
        assert_eq!(facts.entries.len(), 1);
        assert_eq!(facts.minimums.len(), 1);
    }
    #[test]
    fn zero_capacity_and_simulated_reservation_failure_remain_cold() {
        let mut cold = Facts::new(0);
        assert!(matches!(
            cold.admit(id(1), height(1)),
            Admission::NotRetained
        ));
        invariant(&cold);
        let mut fallback = Facts::reserve_with(10, |entries, _, count| {
            entries.try_reserve(count).unwrap();
            false // Simulated later heap reservation failure, not actual OOM.
        });
        assert_eq!(fallback.capacity, 0);
        assert!(matches!(
            fallback.admit(id(1), height(1)),
            Admission::NotRetained
        ));
        invariant(&fallback);
    }
    #[test]
    fn staged_facts_are_private_until_matching_owner_publication() {
        let owner = HeightCache::new(8);
        let foreign = HeightCache::new(8);
        let mut stage = HeightStage::new(owner.clone(), 8);
        assert_eq!(stage.observe(id(1), height(4)), Learning::Retained);
        assert_eq!(stage.lookup(id(1)), Some(height(4)));
        assert_eq!(owner.lookup(id(1)), None);
        foreign.publish(stage.into_snapshot());
        assert_eq!(foreign.lookup(id(1)), None);
        assert_eq!(owner.lookup(id(1)), None);
        let mut stage = HeightStage::new(owner.clone(), 8);
        stage.observe(id(1), height(4));
        owner.publish(stage.into_snapshot());
        assert_eq!(owner.lookup(id(1)), Some(height(4)));
        assert_eq!(HeightCache::new(8).lookup(id(1)), None);
    }
    #[test]
    fn stage_capacity_respects_owner_cap_and_zero_owner_stays_cold() {
        let owner = HeightCache::new(3);
        let mut stage = HeightStage::new(owner, usize::MAX);
        for n in 0..100 {
            stage.observe(id(n), height(n as usize % 10));
        }
        assert_eq!(stage.facts.capacity, 3);
        assert_eq!(stage.facts.entries.len(), 3);
        invariant(&stage.facts);
        let cold = HeightCache::new(0);
        let mut stage = HeightStage::new(cold.clone(), DEFAULT_CAPACITY);
        assert_eq!(stage.observe(id(1), height(3)), Learning::NotRetained);
        assert_eq!(stage.lookup(id(1)), None);
        cold.publish(stage.into_snapshot());
        assert_eq!(cold.lookup(id(1)), None);
    }
    #[test]
    fn abort_and_eviction_do_not_publish_or_change_composition() {
        let owner = HeightCache::new(2);
        let mut stage = HeightStage::new(owner.clone(), 2);
        stage.observe(id(1), height(2));
        drop(stage);
        assert_eq!(owner.lookup(id(1)), None);
        let mut stage = HeightStage::new(owner.clone(), 2);
        let completed_child = height(5); // Caller-held exact result survives eviction.
        stage.observe(id(1), completed_child);
        stage.observe(id(2), height(8));
        stage.observe(id(3), height(9));
        assert_eq!(stage.lookup(id(1)), None);
        assert_eq!(
            ExactHeight::node(Some(completed_child), None),
            Some(height(6))
        );
        invariant(&stage.facts);
    }
    #[test]
    fn conflicting_fact_disables_stage_and_shared_optimization() {
        let owner = HeightCache::new(8);
        let mut stage = HeightStage::new(owner.clone(), 8);
        stage.observe(id(1), height(4));
        owner.publish(stage.into_snapshot());
        let mut stage = HeightStage::new(owner.clone(), 8);
        assert_eq!(stage.observe(id(1), height(5)), Learning::Disabled);
        assert_eq!(stage.lookup(id(1)), None);
        assert_eq!(owner.lookup(id(1)), None);
        assert!(!owner.consistent());
        assert!(!stage.consistent());
    }
    #[test]
    fn conflicting_publish_after_other_stage_also_disables_cache() {
        let owner = HeightCache::new(8);
        let mut first = HeightStage::new(owner.clone(), 8);
        let mut second = HeightStage::new(owner.clone(), 8);
        first.observe(id(1), height(4));
        second.observe(id(1), height(5));
        owner.publish(first.into_snapshot());
        owner.publish(second.into_snapshot());
        assert_eq!(owner.lookup(id(1)), None);
        assert!(!owner.usable());
        assert!(!owner.consistent());
    }
    #[test]
    fn mutex_poison_is_an_advisory_miss_not_a_publication_error() {
        let owner = HeightCache::new(8);
        let shared = owner.clone();
        assert!(
            std::thread::spawn(move || {
                let _guard = shared.facts.lock().unwrap();
                panic!("injected advisory cache poison");
            })
            .join()
            .is_err()
        );
        assert_eq!(owner.lookup(id(1)), None);
        let stage = HeightStage::new(owner.clone(), 8);
        assert!(stage.consistent());
        owner.publish(stage.into_snapshot());
        assert!(owner.consistent());
    }
    #[test]
    fn stage_allocation_disable_keeps_committed_facts_consistent() {
        let owner = HeightCache::new(4);
        let mut first = HeightStage::new(owner.clone(), 4);
        first.observe(id(1), height(2));
        owner.publish(first.into_snapshot());
        let mut stage = HeightStage::new(owner.clone(), 4);
        assert!(matches!(
            stage
                .facts
                .admit_with_reservation(id(2), height(3), |_, _| false),
            Admission::Disabled
        ));
        assert!(stage.consistent());
        assert!(owner.consistent());
        assert_eq!(stage.lookup(id(1)), Some(height(2)));
        assert_eq!(owner.lookup(id(1)), Some(height(2)));
        owner.publish(stage.into_snapshot());
        assert_eq!(owner.lookup(id(1)), Some(height(2)));
    }
    #[test]
    fn disabled_stage_still_detects_conflicts_with_committed_facts() {
        let owner = HeightCache::new(4);
        let mut first = HeightStage::new(owner.clone(), 4);
        first.observe(id(1), height(2));
        owner.publish(first.into_snapshot());
        let mut stage = HeightStage::new(owner.clone(), 4);
        let _ = stage
            .facts
            .admit_with_reservation(id(2), height(3), |_, _| false);
        assert!(stage.consistent());
        assert_eq!(stage.observe(id(1), height(4)), Learning::Disabled);
        assert!(!stage.consistent());
    }
    #[test]
    fn internal_index_heap_conflict_marks_shared_inconsistency() {
        let owner = HeightCache::new(1);
        let mut stage = HeightStage::new(owner.clone(), 1);
        stage.observe(id(1), height(1));
        stage.facts.minimums.clear();
        assert_eq!(stage.observe(id(2), height(2)), Learning::Disabled);
        assert!(!stage.consistent());
        assert!(!owner.consistent());
    }
    #[test]
    fn shape_context_releases_borrows_and_reports_real_conflicts() {
        let owner = HeightCache::new(4);
        let stage = RefCell::new(HeightStage::new(owner, 4));
        let mut context = ShapeContext::new(&stage);
        context.remember(id(1), height(2));
        assert!(stage.try_borrow_mut().is_ok());
        assert_eq!(context.lookup(id(1)), Some(height(2)));
        assert!(stage.try_borrow_mut().is_ok());
        assert!(context.consistent());
        {
            let _held = stage.borrow_mut();
            assert_eq!(context.lookup(id(1)), None);
            context.remember(id(2), height(3));
            assert!(!context.consistent());
        }
        assert!(context.consistent());
        context.remember(id(1), height(4));
        assert!(!context.consistent());
    }
}
