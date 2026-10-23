// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Immutable local drafts and portable signed-identity evidence for GitB.
//!
//! Local draft storage is not yet integrated with identity evidence or shared
//! authority. A durable draft receipt is never an authenticated quorum receipt.

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod authority_store;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod authority_verification;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod backup;
mod codec;
pub mod draft;
pub mod edit;
mod error;
mod id;
pub mod identity;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod repository;
pub mod tree;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod verification;

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use authority_store::{RetainedAction, RetainedActionReceipt};
pub use draft::{Change, CommitRequest, Limits};
pub use error::{Error, Result};
pub use id::{
    ActionId, BranchId, ContentId, CredentialId, DomainId, ElementId, NodeId, ProjectId, ServiceId,
    SessionId, TransactionId, UserId,
};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use repository::{Receipt, Repository, Revision, WriteStats};

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use backup::BackupReport;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use verification::{MaintenanceLimits, VerificationReport};
