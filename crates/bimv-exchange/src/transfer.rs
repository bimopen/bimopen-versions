// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded, resumable local transfer of canonical archives, model deltas and
//! reference-event artifacts, and scene sets. Domain intake verifies the selected scope.
mod inventory_pack;
mod maintenance;
mod manifest;
pub use inventory_pack::{build_inventory_pack_manifest, read_inventory_pack_carrier};
pub use maintenance::discovery::{
    CacheListReport, CacheObservation, CacheTransfer, DiscoveryLimits, MaintenanceObservation,
    MaintenancePhase, MaintenanceStatus, list_cache, list_cached_model_deltas,
    list_cached_model_deltas_cancellable, list_cached_ref_events, maintenance_status,
    observe_cached_model_deltas,
};
pub use maintenance::{
    MaintenanceAction, MaintenanceLimits, MaintenanceReport, MaintenanceRequest,
    ReceivedDeltaRetirement, maintenance,
};
mod receiver;
mod sender;
pub mod stream;
use bimv_core::{ContentId, ProjectId};
pub use manifest::{
    REPLICA_BLOCK_BYTES, build_delta_manifest, build_event_manifest, build_manifest,
    build_replica_manifest, build_scene_set_manifest, read_chunk,
};
pub use receiver::{DeltaPublishError, MissingPage, PreparedDelta, Receiver, TransferPublishError};
pub use sender::Sender;
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_bundle_bytes: u64,
    pub max_chunks: usize,
    pub max_chunk_bytes: usize,
    pub max_manifest_bytes: usize,
    pub max_metadata_bytes: usize,
    /// Native replay and typed audit scratch; excludes stream buffers and RSS.
    pub max_scratch_bytes: usize,
    pub max_objects: u64,
    pub max_branches: u64,
    pub max_transactions: u64,
    pub max_duration: Duration,
    pub max_cache_bytes: u64,
    pub max_cache_entries: usize,
    pub max_transfers: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bundle_bytes: 64 << 20,
            max_chunks: 100_000,
            max_chunk_bytes: 17 << 20,
            max_manifest_bytes: 16 << 20,
            max_metadata_bytes: 1 << 20,
            max_scratch_bytes: 16 << 20,
            max_objects: 80_000,
            max_branches: 10_000,
            max_transactions: 10_000,
            max_duration: Duration::from_secs(30),
            max_cache_bytes: 512 << 20,
            max_cache_entries: 100_000,
            max_transfers: 16,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkKind {
    Prefix,
    Object,
    Reference,
    Transaction,
    RefEvent,
    Trailer,
    Block,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    pub kind: ChunkKind,
    pub offset: u64,
    pub length: u64,
    pub hash: ContentId,
    pub object: Option<ContentId>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub project: ProjectId,
    pub exchange_profile: u8,
    pub backup_profile: u8,
    pub checksum: ContentId,
    /// Backup snapshot, selected model head, event ID or scene index.
    pub backup_snapshot: ContentId,
    pub total_bytes: u64,
    pub chunks: Vec<Chunk>,
}

/// Native work from both verification and guarded publication. These public
/// observations cannot construct a staged-source or admission capability.
#[derive(Clone, Debug, serde::Serialize)]
pub struct TransferImportReport {
    pub verification: crate::BundleReport,
    pub import: crate::ImportReport,
}

/// Keep explicit native budgets; a transfer cap never widens a caller cap.
/// The cooperative deadline excludes no prior phase of this operation.
pub(crate) fn bounded_exchange(
    mut exchange: crate::ExchangeLimits,
    limits: Limits,
    elapsed: Duration,
) -> bimv_core::Result<crate::ExchangeLimits> {
    exchange.maintenance = crate::bundle::remaining_after(exchange, elapsed)?;
    let remaining = limits
        .max_duration
        .checked_sub(elapsed)
        .filter(|duration| !duration.is_zero())
        .ok_or(bimv_core::Error::Limit("transfer duration"))?;
    let object = limits
        .max_chunk_bytes
        .checked_sub(40)
        .ok_or(bimv_core::Error::Limit("transfer object chunk framing"))? as u64;
    exchange.max_bundle_bytes = exchange.max_bundle_bytes.min(limits.max_bundle_bytes);
    exchange.max_metadata_bytes = exchange.max_metadata_bytes.min(limits.max_metadata_bytes);
    exchange.catalog.max_advertisements = exchange
        .catalog
        .max_advertisements
        .min(usize::try_from(limits.max_branches).unwrap_or(usize::MAX));
    exchange.catalog.max_catalog_bytes = exchange
        .catalog
        .max_catalog_bytes
        .min(limits.max_metadata_bytes);
    exchange.maintenance.max_objects = exchange.maintenance.max_objects.min(limits.max_objects);
    exchange.maintenance.max_branches = exchange.maintenance.max_branches.min(limits.max_branches);
    exchange.maintenance.max_transactions = exchange
        .maintenance
        .max_transactions
        .min(limits.max_transactions);
    exchange.maintenance.max_object_bytes = exchange.maintenance.max_object_bytes.min(object);
    exchange.maintenance.max_resource_bytes = exchange.maintenance.max_resource_bytes.min(object);
    exchange.maintenance.max_descriptor_bytes =
        exchange.maintenance.max_descriptor_bytes.min(object);
    exchange.maintenance.max_scratch_bytes = exchange
        .maintenance
        .max_scratch_bytes
        .min(limits.max_scratch_bytes as u64);
    exchange.maintenance.max_bytes = exchange.maintenance.max_bytes.min(limits.max_bundle_bytes);
    exchange.maintenance.max_duration = exchange.maintenance.max_duration.min(remaining);
    exchange.maintenance.rebase_audit.max_scratch_bytes = exchange
        .maintenance
        .rebase_audit
        .max_scratch_bytes
        .min(limits.max_scratch_bytes as u64);
    exchange.maintenance.rebase_audit.max_duration = exchange
        .maintenance
        .rebase_audit
        .max_duration
        .min(remaining);
    Ok(exchange)
}

/// One cooperative clock for a complete owner lifetime or nested operation.
/// Filesystem calls cannot be preempted; no fresh project ACK is followed by a
/// fallible elapsed-time check. Distinct CLI invocations start distinct budgets.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Deadline {
    started: std::time::Instant,
    maximum: Duration,
}
impl Deadline {
    pub(crate) fn new(maximum: Duration) -> Self {
        Self {
            started: std::time::Instant::now(),
            maximum,
        }
    }
    pub(crate) fn elapsed(self) -> Duration {
        self.started.elapsed()
    }
    pub(crate) fn remaining(self) -> bimv_core::Result<Duration> {
        self.maximum
            .checked_sub(self.elapsed())
            .filter(|d| !d.is_zero())
            .ok_or(bimv_core::Error::Limit("transfer duration"))
    }
    pub(crate) fn check(self) -> bimv_core::Result<()> {
        self.remaining().map(|_| ())
    }
}

fn check_cancelled(cancellation: &dyn bimv_core::adapter::Cancellation) -> bimv_core::Result<()> {
    if cancellation.is_cancelled() {
        return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
    }
    Ok(())
}

// A concurrent test worker's fork can retain another thread's flock descriptor
// until exec closes it. Only quiescent fixtures retry that exact transient busy
// result; production ownership and intentional busy-refusal tests are unchanged.
#[cfg(test)]
pub(crate) fn quiescent_cache<T>(
    mut reopen: impl FnMut() -> bimv_core::Result<T>,
) -> bimv_core::Result<T> {
    let started = std::time::Instant::now();
    loop {
        match reopen() {
            Err(bimv_core::Error::StorageBusy("transfer cache")) => {
                assert!(
                    started.elapsed() < Duration::from_secs(2),
                    "quiescent cache reopen remained busy"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_native_work_inherits_each_outer_deadline() {
        let mut exchange = crate::ExchangeLimits::default();
        exchange.maintenance.max_duration = Duration::from_secs(9);
        exchange.maintenance.rebase_audit.max_duration = Duration::from_secs(7);
        let actual = bounded_exchange(exchange, Limits::default(), Duration::from_secs(3)).unwrap();
        assert_eq!(actual.maintenance.max_duration, Duration::from_secs(6));
        assert_eq!(
            actual.maintenance.rebase_audit.max_duration,
            Duration::from_secs(4)
        );
        assert!(bounded_exchange(exchange, Limits::default(), Duration::from_secs(9)).is_err());
        let expired_typed =
            bounded_exchange(exchange, Limits::default(), Duration::from_secs(8)).unwrap();
        assert!(
            expired_typed
                .maintenance
                .rebase_audit
                .max_duration
                .is_zero()
        );
    }
}
