// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::ContentId;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("{0} is busy")]
    StorageBusy(&'static str),
    #[error("storage is quarantined: {0}")]
    StorageQuarantined(String),
    #[error("storage outcome is uncertain: {0}")]
    StorageUncertain(String),
    #[error("legacy storage is read-only; explicit verified adoption is required")]
    LegacyStorageReadOnly,
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("repository integrity error: {0}")]
    Integrity(String),
    #[error("missing object {0}")]
    Missing(ContentId),
    #[error("branch does not exist: {0}")]
    BranchMissing(String),
    #[error("branch already exists: {0}")]
    BranchExists(String),
    #[error("branch head changed; no changes were applied")]
    HeadChanged,
    #[error("element precondition failed: {0}")]
    Precondition(String),
    #[error("transaction identifier was reused for different content")]
    TransactionReused,
    #[error("configured limit exceeded: {0}")]
    Limit(&'static str),
}

impl Error {
    /// Stable, language-independent classification for client diagnostics.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "io",
            Self::Storage(_) => "storage",
            Self::StorageBusy(_) => "storage_busy",
            Self::StorageQuarantined(_) => "storage_quarantined",
            Self::StorageUncertain(_) => "storage_uncertain",
            Self::LegacyStorageReadOnly => "legacy_storage_read_only",
            Self::Invalid(_) => "invalid",
            Self::Integrity(_) => "integrity",
            Self::Missing(_) => "missing_object",
            Self::BranchMissing(_) => "missing_branch",
            Self::BranchExists(_) => "branch_exists",
            Self::HeadChanged => "head_changed",
            Self::Precondition(_) => "precondition",
            Self::TransactionReused => "transaction_reused",
            Self::Limit(_) => "limit",
        }
    }
}

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
macro_rules! storage_error {
    ($($ty:ty),+ $(,)?) => {$(
        impl From<$ty> for Error {
            fn from(error: $ty) -> Self { Self::Storage(error.to_string()) }
        }
    )+};
}
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
impl From<redb::DatabaseError> for Error {
    fn from(error: redb::DatabaseError) -> Self {
        match error {
            redb::DatabaseError::DatabaseAlreadyOpen => Self::StorageBusy("repository"),
            _ => Self::Storage(error.to_string()),
        }
    }
}

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
storage_error!(
    redb::TransactionError,
    redb::TableError,
    redb::StorageError,
    redb::CommitError,
    redb::SetDurabilityError,
);
