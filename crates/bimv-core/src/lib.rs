// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Incremental drafts, public authority evidence, and exact signed local edits.
//!
//! Signed local realization binds exact opaque intent and retained content.
//! Neither local durability nor a valid signature is shared quorum admission.

pub mod adapter;
pub mod project_directory;

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod authority_store;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod authority_verification;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod backup;
mod blob_hashing;
pub use blob_hashing::{CpuExecution, CpuHashingStats};
mod codec;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod credential_store;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod credential_verification;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod dag_upgrade;
mod delta_offer;
pub use delta_offer::{DeltaBaseOffer, MAX_DELTA_BASE_CANDIDATES};
pub mod draft;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod draft_profile;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use draft_profile::LocalDraftCapabilities;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod draft_pair;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod draft_replay;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use draft_replay::{MAX_VALUE_PAGE_ROWS, SelectedValue};
pub mod edit;
mod error;
mod id;
pub mod identity;
pub mod merge_commit;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod merge_store;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod native_write;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod policy_write;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod private_temp;
pub mod realization_data;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod realization_store;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod realization_verification;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod rebase_audit_limits;
pub mod rebase_data;
pub mod rebase_guarded;
pub mod rebase_request;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod rebase_store;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod rebase_writer_limits;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use rebase_store::{PreparedRebaseStart, PreparedRebaseWorkspace, RetainedRebaseInspection};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod ref_store;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use ref_store::RebasePublicationReceipt;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod ref_upgrade;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use rebase_audit_limits::{RebaseAuditLimits, RebaseAuditReport};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod rebase_verification;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use rebase_verification::RebaseWorkspaceInspection;
pub mod record_read;
pub mod ref_event;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod ref_namespace;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod ref_verification;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod replica_inventory;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use replica_inventory::{
    PinnedReplicaInventory, PinnedReplicaInventoryDifference, ReplicaInventoryCheckpoint,
    ReplicaInventoryCursor, ReplicaInventoryDifferenceCursor, ReplicaInventoryDifferenceLimits,
    ReplicaInventoryDifferencePage, ReplicaInventoryDifferenceRow, ReplicaInventoryDifferenceWork,
    ReplicaInventoryKey, ReplicaInventoryLimits, ReplicaInventoryPage, ReplicaInventoryRead,
    ReplicaInventoryRow, ReplicaInventorySummary, ReplicaInventoryWork,
};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod replica_delta;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod replica_intake;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod replica_pull;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod repository;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod revert;
mod revert_data;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub mod review;
pub mod revision;
pub mod revision_graph;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod schema;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod shape_cache;
pub mod storage_delta;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod storage_floor;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod storage_pending;
#[cfg(all(test, feature = "native-store", not(target_family = "wasm")))]
mod storage_pending_crash;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod storage_recovery;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use storage_pending::{
    PreparedActualState, PreparedRecoveryLimits, PreparedRecoveryReport, PreparedRecoverySummary,
    PreparedStorageRecovery,
};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod storage_status;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use project_directory::InventoryRepository;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use storage_recovery::{RecoveryLimits, RecoveryReport};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use storage_status::{InventorySnapshot, StorageStatus};
pub mod tree;
mod tree_changes;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
mod verification;
pub mod workflow;

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use authority_store::{RetainedAction, RetainedActionReceipt};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use credential_store::{ProjectCredential, ProjectCredentialBinding};
pub use draft::{Change, CommitRequest, Limits};
pub use error::{Error, Result};
pub use id::{
    ActionId, BranchId, ContentId, CredentialId, DomainId, ElementId, EnrollmentId, NodeId,
    ProjectId, RebaseOperationId, ServiceId, SessionId, TransactionId, UserId, WorkflowOperationId,
};
pub use merge_commit::MergeCommitRequest;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use merge_store::{MergeParentLimits, VerifiedMergeParents};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use policy_write::PreparedPolicyWrite;
pub use realization_data::BranchBinding;
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use realization_store::{RealizationContext, RealizationReceipt, SignedEditRequest};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub mod record_history;
pub mod record_history_data;
pub use record_read::{RecordReadLimits, RecordReadReport};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use repository::{
    BranchHead, BranchPage, MAX_BRANCH_PAGE_ROWS, Receipt, Repository, RepositoryCacheEpoch,
    RepositoryProfile, WriteStats,
};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use revert::{PreparedLocalRevert, RevertLimits, RevertRequest};
pub use revert_data::{RevertPlan, RevertRecord, RevertSelection, RevertStatus};
pub use revision::{MergeRevision, Revision, RevisionEnvelope};

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use backup::{
    BackupReport, DraftBackupHeader, RefEventArtifact, RefEventArtifactKind, RefEventCapsuleReport,
    RefEventDeltaReport, RefEventFrame, RefEventFrameKind, RefEventImportReport,
    inspect_draft_backup_header, inspect_ref_event_artifact,
};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use verification::{MaintenanceLimits, PreparedNativeInventoryClosure, VerificationReport};

#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use replica_delta::{
    DELTA_HEADER_BYTES, DeltaBase, DeltaExport, DeltaExportRequest, DeltaFrame, DeltaImport,
    DeltaSelection, ReadOnlyDeltaRequest, inspect_local_delta, inspect_local_delta_header,
};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use replica_intake::{IncomingRef, IntakeReport};
#[cfg(all(feature = "native-store", not(target_family = "wasm")))]
pub use replica_pull::{LocalPullReport, ModelTransferScope};
