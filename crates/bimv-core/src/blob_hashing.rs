// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded CPU execution for independent immutable BLOB hashes.
//!
//! Borrowed payloads are never copied. The coordinator still performs every
//! native lookup, collision check and mutation. Logical metadata reservations
//! exclude native thread/runtime allocations, thread stacks and process RSS.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};

const DEFAULT_MIN_PARALLEL_BYTES: usize = 1 << 20;
const MAX_WORKERS: usize = 32;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Execution {
    Serial,
    Automatic(usize),
    Bounded(usize),
}

/// Local execution policy, not persisted identity or an authorization grant.
/// Serial remains the default until separate measurements qualify other modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuExecution {
    execution: Execution,
    min_parallel_bytes: usize,
}
impl Default for CpuExecution {
    fn default() -> Self {
        Self::serial()
    }
}
impl CpuExecution {
    pub const fn serial() -> Self {
        Self {
            execution: Execution::Serial,
            min_parallel_bytes: DEFAULT_MIN_PARALLEL_BYTES,
        }
    }
    /// Capture native worker availability now, capped at eight participants.
    /// The copied policy remains stable between metadata reservation and worker
    /// execution. Reconstruct/reconfigure it explicitly to refresh availability.
    /// Unsupported targets, including WebAssembly, retain serial execution.
    pub fn automatic() -> Self {
        let workers = if cfg!(target_family = "wasm") {
            1
        } else {
            std::thread::available_parallelism().map_or(1, usize::from)
        };
        Self::captured_automatic(workers)
    }
    fn captured_automatic(workers: usize) -> Self {
        Self {
            execution: Execution::Automatic(workers.clamp(1, 8)),
            min_parallel_bytes: DEFAULT_MIN_PARALLEL_BYTES,
        }
    }
    pub fn bounded(workers: usize) -> Result<Self> {
        if !(1..=MAX_WORKERS).contains(&workers) {
            return Err(Error::Invalid(
                "CPU worker count must be between 1 and 32".into(),
            ));
        }
        Ok(Self {
            execution: Execution::Bounded(workers),
            min_parallel_bytes: DEFAULT_MIN_PARALLEL_BYTES,
        })
    }
    pub const fn with_min_parallel_bytes(mut self, bytes: usize) -> Self {
        self.min_parallel_bytes = bytes;
        self
    }
    #[cfg(any(test, all(feature = "native-store", not(target_family = "wasm"))))]
    fn workers(self) -> usize {
        if cfg!(target_family = "wasm") {
            return 1;
        }
        match self.execution {
            Execution::Serial => 1,
            Execution::Automatic(workers) => workers,
            Execution::Bounded(n) => n,
        }
    }
}

/// Participant counts describe successful scheduling, not simultaneous CPU
/// overlap. An eligible batch can fall back entirely to the coordinator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuHashingStats {
    pub batches: u64,
    /// All values in batches with at least one successful worker spawn.
    pub parallel_values: u64,
    pub parallel_bytes: u64,
    /// Maximum successful worker spawns plus the coordinator in one batch.
    pub max_workers: usize,
    pub spawn_fallbacks: u64,
}
impl CpuHashingStats {
    /// Checked atomic aggregation: overflow leaves the previous report intact.
    pub fn merge(&mut self, other: Self) -> Result<()> {
        let combined = Self {
            batches: self
                .batches
                .checked_add(other.batches)
                .ok_or(Error::Limit("CPU hashing batches"))?,
            parallel_values: self
                .parallel_values
                .checked_add(other.parallel_values)
                .ok_or(Error::Limit("CPU hashing values"))?,
            parallel_bytes: self
                .parallel_bytes
                .checked_add(other.parallel_bytes)
                .ok_or(Error::Limit("CPU hashing bytes"))?,
            max_workers: self.max_workers.max(other.max_workers),
            spawn_fallbacks: self
                .spawn_fallbacks
                .checked_add(other.spawn_fallbacks)
                .ok_or(Error::Limit("CPU hashing fallbacks"))?,
        };
        *self = combined;
        Ok(())
    }
}

#[cfg(any(test, all(feature = "native-store", not(target_family = "wasm"))))]
mod batch {
    use super::*;
    use crate::{Change, ContentId};
    use sha2::{Digest, Sha256};
    pub(crate) const MAX_HASH_BATCH_VALUES: usize = 4096;
    /// Conservative simultaneous jobs, aligned proofs, worker-return vectors,
    /// handles and fixed metadata. Input references/payloads and native thread
    /// stacks/runtime overhead are not included. Reserve BEFORE prepare_batch.
    pub(crate) fn metadata_scratch(change_count: usize) -> Result<u64> {
        if change_count > MAX_HASH_BATCH_VALUES {
            return Err(Error::Limit("CPU hash batch values"));
        }
        (change_count as u64)
            .checked_mul(256)
            .and_then(|n| n.checked_add(16 << 10))
            .ok_or(Error::Limit("CPU hash metadata"))
    }
    fn eligibility(
        changes: &[&Change],
        execution: CpuExecution,
    ) -> Result<Option<(usize, usize, usize)>> {
        if changes.len() > MAX_HASH_BATCH_VALUES {
            return Err(Error::Limit("CPU hash batch values"));
        }
        let workers = execution.workers();
        if workers <= 1 {
            return Ok(None);
        }
        let mut count = 0usize;
        let mut bytes = 0usize;
        for change in changes {
            if let Some(value) = &change.value {
                count += 1;
                bytes = bytes
                    .checked_add(value.len())
                    .ok_or(Error::Limit("CPU hash payload bytes"))?;
            }
        }
        if count < 2 || bytes < execution.min_parallel_bytes {
            return Ok(None);
        }
        Ok(Some((workers.min(count), count, bytes)))
    }
    pub(crate) fn batch_eligible(changes: &[&Change], execution: CpuExecution) -> Result<bool> {
        Ok(eligibility(changes, execution)?.is_some())
    }
    /// Private capability bound to the exact borrowed byte slice. Only this
    /// module can mint its identity, and no public digest is accepted as proof.
    #[derive(Clone, Copy)]
    pub(crate) struct HashedBlob<'a> {
        value: &'a [u8],
        id: ContentId,
    }
    impl<'a> HashedBlob<'a> {
        pub(crate) fn value(&self) -> &'a [u8] {
            self.value
        }
        pub(crate) fn id(&self) -> ContentId {
            self.id
        }
    }
    pub(crate) struct HashedBatch<'a> {
        entries: Vec<Option<HashedBlob<'a>>>,
        stats: CpuHashingStats,
    }
    impl<'a> HashedBatch<'a> {
        pub(crate) fn get(&self, index: usize) -> Option<&HashedBlob<'a>> {
            self.entries.get(index).and_then(Option::as_ref)
        }
        pub(crate) fn stats(&self) -> CpuHashingStats {
            self.stats
        }
    }
    type Job<'a> = (usize, &'a [u8]);
    type Output<'a> = Vec<(usize, HashedBlob<'a>)>;
    fn hash_chunk<'a>(jobs: &[Job<'a>]) -> Result<Output<'a>> {
        let mut out = Vec::new();
        out.try_reserve_exact(jobs.len())
            .map_err(|_| Error::Limit("CPU hashing result allocation"))?;
        for &(index, value) in jobs {
            let mut hash = Sha256::new();
            hash.update(b"GB\x01\0");
            hash.update(value);
            out.push((
                index,
                HashedBlob {
                    value,
                    id: ContentId::from_bytes(hash.finalize().into()),
                },
            ));
        }
        Ok(out)
    }
    #[derive(Default)]
    struct Faults {
        fail_spawn: Option<usize>,
        panic_worker: Option<usize>,
    }
    pub(crate) fn prepare_batch<'a>(
        changes: &[&'a Change],
        execution: CpuExecution,
    ) -> Result<Option<HashedBatch<'a>>> {
        prepare_inner(changes, execution, Faults::default())
    }
    fn prepare_inner<'a>(
        changes: &[&'a Change],
        execution: CpuExecution,
        faults: Faults,
    ) -> Result<Option<HashedBatch<'a>>> {
        let Some((workers, count, bytes)) = eligibility(changes, execution)? else {
            return Ok(None);
        };
        let mut jobs = Vec::new();
        jobs.try_reserve_exact(count)
            .map_err(|_| Error::Limit("CPU hashing job allocation"))?;
        for (index, change) in changes.iter().enumerate() {
            if let Some(value) = &change.value {
                jobs.push((index, value.as_slice()));
            }
        }
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(changes.len())
            .map_err(|_| Error::Limit("CPU hashing proof allocation"))?;
        entries.resize(changes.len(), None);
        let mut results: Vec<Option<Result<Output<'a>>>> = Vec::new();
        results
            .try_reserve_exact(workers)
            .map_err(|_| Error::Limit("CPU hashing worker allocation"))?;
        results.resize_with(workers, || None);
        let mut stats = CpuHashingStats {
            batches: 1,
            max_workers: 1,
            ..Default::default()
        };
        std::thread::scope(|scope| -> Result<()> {
            let mut handles = Vec::new();
            handles
                .try_reserve_exact(workers - 1)
                .map_err(|_| Error::Limit("CPU hashing handle allocation"))?;
            for (index, result) in results.iter_mut().enumerate().take(workers).skip(1) {
                let chunk = &jobs[index * count / workers..(index + 1) * count / workers];
                // Immutable chunk references are Copy: failed spawn drops only
                // its closure, so the same borrowed work can run on the caller.
                let panic_worker = faults.panic_worker == Some(index);
                let spawned = if faults.fail_spawn == Some(index) {
                    Err(std::io::Error::other("injected CPU worker spawn failure"))
                } else {
                    std::thread::Builder::new().spawn_scoped(scope, move || {
                        if panic_worker {
                            panic!("injected CPU hashing worker panic");
                        }
                        hash_chunk(chunk)
                    })
                };
                match spawned {
                    Ok(handle) => {
                        stats.max_workers += 1;
                        handles.push((index, handle));
                    }
                    Err(_) => {
                        stats.spawn_fallbacks += 1;
                        *result = Some(hash_chunk(chunk));
                    }
                }
            }
            results[0] = Some(hash_chunk(&jobs[..count / workers]));
            // Join EVERY worker even when a prior one fails. Only the owning
            // coordinator publishes proofs, after deterministic ordered checks.
            for (index, handle) in handles {
                results[index] = Some(match handle.join() {
                    Ok(value) => value,
                    Err(_) => Err(Error::Storage("CPU hashing worker panicked".into())),
                });
            }
            Ok(())
        })?;
        for result in results {
            for (index, proof) in
                result.ok_or_else(|| Error::Integrity("missing CPU hashing result".into()))??
            {
                entries[index] = Some(proof);
            }
        }
        if stats.max_workers > 1 {
            stats.parallel_values = count as u64;
            stats.parallel_bytes =
                u64::try_from(bytes).map_err(|_| Error::Limit("CPU hashing payload bytes"))?;
        }
        Ok(Some(HashedBatch { entries, stats }))
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::ElementId;
        fn changes() -> Vec<Change> {
            vec![
                Change {
                    element: ElementId::from_bytes([1; 16]),
                    expected: None,
                    value: None,
                },
                Change {
                    element: ElementId::from_bytes([2; 16]),
                    expected: None,
                    value: Some(vec![]),
                },
                Change {
                    element: ElementId::from_bytes([3; 16]),
                    expected: None,
                    value: Some(vec![0, 255, 1, 3]),
                },
                Change {
                    element: ElementId::from_bytes([4; 16]),
                    expected: None,
                    value: Some(vec![9; 1024]),
                },
                Change {
                    element: ElementId::from_bytes([5; 16]),
                    expected: None,
                    value: Some(vec![11; 1024]),
                },
            ]
        }
        fn independent(value: &[u8]) -> ContentId {
            let mut raw = vec![b'G', b'B', 1, 0];
            raw.extend_from_slice(value);
            ContentId::hash(&raw)
        }
        #[test]
        fn serial_threshold_and_single_value_need_no_batch() {
            let c = changes();
            let refs: Vec<_> = c.iter().collect();
            for execution in [
                CpuExecution::serial(),
                CpuExecution::bounded(1).unwrap(),
                CpuExecution::bounded(4).unwrap(),
            ] {
                assert!(!batch_eligible(&refs, execution).unwrap());
                assert!(prepare_batch(&refs, execution).unwrap().is_none());
            }
            assert!(
                prepare_batch(
                    &refs[1..2],
                    CpuExecution::bounded(4).unwrap().with_min_parallel_bytes(0)
                )
                .unwrap()
                .is_none()
            );
        }
        #[cfg(not(target_family = "wasm"))]
        #[test]
        fn bounded_two_and_four_workers_hash_exact_header_with_aligned_empty_and_delete() {
            for workers in [2, 4] {
                let c = changes();
                let refs: Vec<_> = c.iter().collect();
                let b = prepare_batch(
                    &refs,
                    CpuExecution::bounded(workers)
                        .unwrap()
                        .with_min_parallel_bytes(0),
                )
                .unwrap()
                .unwrap();
                assert!(b.get(0).is_none());
                for (index, change) in c.iter().enumerate().skip(1) {
                    let proof = b.get(index).unwrap();
                    assert_eq!(proof.value(), change.value.as_ref().unwrap());
                    assert_eq!(proof.id(), independent(proof.value()));
                }
                assert_eq!(
                    b.stats(),
                    CpuHashingStats {
                        batches: 1,
                        parallel_values: 4,
                        parallel_bytes: 2052,
                        max_workers: workers,
                        spawn_fallbacks: 0
                    }
                );
            }
        }
        #[cfg(not(target_family = "wasm"))]
        #[test]
        fn captured_automatic_eligibility_and_execution_use_the_same_policy() {
            let c = changes();
            let refs: Vec<_> = c.iter().collect();
            let execution = CpuExecution::captured_automatic(1).with_min_parallel_bytes(0);
            assert!(!batch_eligible(&refs, execution).unwrap());
            assert!(prepare_batch(&refs, execution).unwrap().is_none());
            let execution = CpuExecution::captured_automatic(4).with_min_parallel_bytes(0);
            assert!(batch_eligible(&refs, execution).unwrap());
            let reserved = metadata_scratch(refs.len()).unwrap();
            let copied = execution;
            let batch = prepare_batch(&refs, copied).unwrap().unwrap();
            assert_eq!(batch.stats().max_workers, 4);
            assert_eq!(reserved, metadata_scratch(refs.len()).unwrap());
        }
        #[test]
        fn batches_and_metadata_are_explicitly_bounded() {
            let c = changes();
            let refs = vec![&c[1]; MAX_HASH_BATCH_VALUES + 1];
            assert!(metadata_scratch(refs.len()).is_err());
            assert!(
                batch_eligible(
                    &refs,
                    CpuExecution::bounded(2).unwrap().with_min_parallel_bytes(0)
                )
                .is_err()
            );
            assert!(
                prepare_batch(
                    &refs,
                    CpuExecution::bounded(2).unwrap().with_min_parallel_bytes(0)
                )
                .is_err()
            );
            assert_eq!(metadata_scratch(4096).unwrap(), (4096 * 256 + 16384) as u64);
        }
        #[cfg(not(target_family = "wasm"))]
        #[test]
        fn failed_spawn_recomputes_unspawned_chunk_and_retains_all_ordered_proofs() {
            let c = changes();
            let refs: Vec<_> = c.iter().collect();
            let b = prepare_inner(
                &refs,
                CpuExecution::bounded(4).unwrap().with_min_parallel_bytes(0),
                Faults {
                    fail_spawn: Some(2),
                    panic_worker: None,
                },
            )
            .unwrap()
            .unwrap();
            assert_eq!(b.stats().spawn_fallbacks, 1);
            assert_eq!(b.stats().max_workers, 3);
            for (index, change) in c.iter().enumerate().skip(1) {
                assert_eq!(
                    b.get(index).unwrap().id(),
                    independent(change.value.as_ref().unwrap())
                );
            }
        }
        #[cfg(not(target_family = "wasm"))]
        #[test]
        fn panicked_worker_returns_structured_failure_after_all_workers_join() {
            let c = changes();
            let refs: Vec<_> = c.iter().collect();
            assert!(
                matches!(prepare_inner(&refs,CpuExecution::bounded(4).unwrap().with_min_parallel_bytes(0),Faults{fail_spawn:None,panic_worker:Some(1)}),Err(Error::Storage(ref message)) if message=="CPU hashing worker panicked")
            );
        }
    }
}
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub(crate) use batch::{
    HashedBlob, MAX_HASH_BATCH_VALUES, batch_eligible, metadata_scratch, prepare_batch,
};

#[cfg(test)]
mod config_tests {
    use super::*;
    #[test]
    fn worker_options_are_explicit_and_serial_is_default() {
        assert_eq!(CpuExecution::default(), CpuExecution::serial());
        assert!(CpuExecution::bounded(0).is_err());
        assert!(CpuExecution::bounded(33).is_err());
        assert!(CpuExecution::bounded(32).is_ok());
        assert_ne!(CpuExecution::automatic(), CpuExecution::serial());
    }
    #[test]
    fn automatic_configuration_captures_a_stable_capped_worker_policy() {
        let automatic = CpuExecution::automatic();
        let copied = automatic;
        assert_eq!(automatic.workers(), copied.workers());
        assert!((1..=8).contains(&automatic.workers()));
        for available in [0, 1, 2, 4, 8, 64] {
            let execution = CpuExecution::captured_automatic(available);
            let copied = execution.with_min_parallel_bytes(0);
            let expected = if cfg!(target_family = "wasm") {
                1
            } else {
                available.clamp(1, 8)
            };
            assert_eq!(execution.workers(), expected);
            assert_eq!(copied.workers(), expected);
        }
    }
    #[test]
    fn stats_merge_is_checked_and_does_not_partially_update() {
        let mut a = CpuHashingStats {
            batches: 1,
            parallel_values: u64::MAX,
            ..Default::default()
        };
        let before = a;
        assert!(
            a.merge(CpuHashingStats {
                batches: 2,
                parallel_values: 1,
                ..Default::default()
            })
            .is_err()
        );
        assert_eq!(a, before);
        let mut a = CpuHashingStats::default();
        a.merge(CpuHashingStats {
            batches: 2,
            max_workers: 4,
            spawn_fallbacks: 1,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(a.batches, 2);
        assert_eq!(a.max_workers, 4);
        assert_eq!(a.spawn_fallbacks, 1);
    }
}
