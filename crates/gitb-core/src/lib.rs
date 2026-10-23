// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Immutable, incremental local draft storage for GitB.
//!
//! This initial layer has no shared authority or verified user identity. A local
//! durable receipt is never a quorum confirmation or an authenticated approval.

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod backup;
mod codec;
mod error;
mod id;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod repository;
pub mod tree;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod verification;

pub use error::{Error, Result};
pub use id::{ContentId, ElementId, ProjectId, TransactionId};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use repository::{Change, CommitRequest, Limits, Receipt, Repository, Revision, WriteStats};

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use backup::BackupReport;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use verification::{MaintenanceLimits, VerificationReport};
