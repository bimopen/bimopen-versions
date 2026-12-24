// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared native session ownership, format retirement and retained reservations.
//!
//! This owner has no revision cursor, model validation or prepared proof. Its
//! storage services do not establish those. Association binds ownership only;
//! captured capabilities describe a project and storage format, not model validity,
//! physical-replica identity or authorization. Adapter evidence stays separate.
use crate::{
    CommitRequest, Error, LocalDraftCapabilities, Receipt, Repository, RepositoryProfile, Result,
};
use std::{
    cell::Cell,
    sync::{Arc, Mutex},
};

pub(crate) mod followup;
pub use followup::{FixedRevisionFollowup, RetainedPair, RevisionSlot};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionPendingLimits {
    pub max_leases: usize,
    pub max_bytes: usize,
}
impl Default for SessionPendingLimits {
    fn default() -> Self {
        Self {
            max_leases: 32,
            max_bytes: 128 << 20,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionPendingUsage {
    pub leases: usize,
    pub bytes: usize,
}

/// Opaque identity of one in-process owner. Cloning it does not create another
/// owner, reset limits, or establish baseline or publication evidence.
#[derive(Clone)]
pub struct SessionAssociation(Arc<()>);
impl SessionAssociation {
    pub fn same_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl std::fmt::Debug for SessionAssociation {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("SessionAssociation { .. }")
    }
}
struct PendingLedger {
    usage: Mutex<SessionPendingUsage>,
    limits: SessionPendingLimits,
}
impl PendingLedger {
    fn reserve(self: &Arc<Self>, bytes: usize) -> Result<SessionLease> {
        let mut usage = self
            .usage
            .lock()
            .map_err(|_| Error::Invalid("session pending ledger poisoned".into()))?;
        let leases = usage
            .leases
            .checked_add(1)
            .ok_or(Error::Limit("session pending count overflow"))?;
        let total = usage
            .bytes
            .checked_add(bytes)
            .ok_or(Error::Limit("session pending byte overflow"))?;
        if leases > self.limits.max_leases || total > self.limits.max_bytes {
            return Err(Error::Limit("session pending capacity"));
        }
        // A failed reservation never changes either counter.
        *usage = SessionPendingUsage {
            leases,
            bytes: total,
        };
        Ok(SessionLease {
            ledger: Arc::clone(self),
            bytes,
        })
    }
}
/// One retained count/byte reservation. It can outlive its owner and releases
/// exactly once on drop. There is no public reset, clone or manual release.
pub struct SessionLease {
    ledger: Arc<PendingLedger>,
    bytes: usize,
}
impl SessionLease {
    /// Internal incremental admission before retaining another owned buffer.
    /// This never creates a lease or resets the shared lifetime allowance.
    pub(crate) fn grow(&mut self, additional: usize) -> Result<()> {
        let own = self
            .bytes
            .checked_add(additional)
            .ok_or(Error::Limit("session lease byte overflow"))?;
        let mut usage = self
            .ledger
            .usage
            .lock()
            .map_err(|_| Error::Invalid("session pending ledger poisoned".into()))?;
        let total = usage
            .bytes
            .checked_add(additional)
            .filter(|n| *n <= self.ledger.limits.max_bytes)
            .ok_or(Error::Limit("session pending capacity"))?;
        usage.bytes = total;
        self.bytes = own;
        Ok(())
    }
}
impl std::fmt::Debug for SessionLease {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("SessionLease")
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}
impl Drop for SessionLease {
    fn drop(&mut self) {
        // Poison must not strand retained storage. Future reservations and
        // observations still refuse the poisoned ledger; cleanup alone recovers.
        let mut usage = self
            .ledger
            .usage
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        usage.leases = usage.leases.saturating_sub(1);
        usage.bytes = usage.bytes.saturating_sub(self.bytes);
    }
}

/// One repository/branch ownership scope, deliberately without model state.
/// Adapters retain their existing sole cursor until its checked adoption can be
/// shared without introducing public, caller-constructed validation authority.
pub struct SessionOwner<'repo> {
    repository: &'repo Repository,
    capabilities: LocalDraftCapabilities,
    branch: String,
    association: SessionAssociation,
    ledger: Arc<PendingLedger>,
    retired: Cell<bool>,
}
impl<'repo> SessionOwner<'repo> {
    fn publication_error(&self, error: Error) -> Error {
        if !matches!(
            error,
            Error::HeadChanged
                | Error::Precondition(_)
                | Error::TransactionReused
                | Error::Limit(_)
                | Error::LegacyStorageReadOnly
        ) {
            self.retire();
        }
        error
    }
    /// Read and independently verify an exact historical request outcome.
    /// This is a storage service, not prepared model evidence or permission to
    /// adopt a cursor. A miss neither reserves a transaction nor publishes it.
    pub fn retained_request(&self, request: &CommitRequest) -> Result<Option<Receipt>> {
        self.retained_request_bounded(request, self.repository.draft_limits())
    }
    fn retained_request_bounded(
        &self,
        request: &CommitRequest,
        limits: crate::Limits,
    ) -> Result<Option<Receipt>> {
        self.ready()?;
        let retained = self
            .repository
            .retained_draft_receipt_capabilities(request, self.capabilities)
            .map_err(|error| self.publication_error(error))?;
        if let Some(receipt) = &retained
            && let Err(error) =
                self.repository
                    .verify_draft_revision(receipt.revision, request, limits)
        {
            self.retire();
            return Err(error);
        }
        self.ready()?;
        Ok(retained)
    }
    /// Guarded LocalDraft writer service for an already staged request. This
    /// does not validate adapter semantics, bind a preparation or move a cursor.
    /// The owning session must check association and its current baseline, and
    /// finish every fallible effect before entry. A raced replay is independently
    /// checked. No fallible work follows a genuinely fresh durable ACK here.
    pub fn publish_request(&self, request: &CommitRequest) -> Result<Receipt> {
        self.ready()?;
        let receipt = self
            .repository
            .commit_in_local_draft_capabilities(request, self.capabilities)
            .map_err(|error| self.publication_error(error))?;
        if receipt.replayed
            && let Err(error) = self.repository.verify_draft_revision(
                receipt.revision,
                request,
                self.repository.draft_limits(),
            )
        {
            self.retire();
            return Err(error);
        }
        Ok(receipt)
    }
    /// Capture healthy LocalDraft format and check the named branch lookup.
    /// An existing branch with no commits is allowed. Historical model
    /// selection belongs to the adapter: no head/revision is captured here.
    /// Zero pending limits are valid and cause subsequent reservation refusal.
    pub fn capture(
        repository: &'repo Repository,
        branch: String,
        limits: SessionPendingLimits,
    ) -> Result<Self> {
        Self::capture_checked(repository, branch, limits, true)
    }
    /// Capture a raw storage/history scope without requiring a live branch
    /// name. This grants no branch existence, freshness or model evidence.
    /// Fresh publication still enforces native branch/CAS guards; exact old
    /// facts can be observed after names have moved or disappeared.
    pub fn capture_history(
        repository: &'repo Repository,
        branch: String,
        limits: SessionPendingLimits,
    ) -> Result<Self> {
        Self::capture_checked(repository, branch, limits, false)
    }
    fn capture_checked(
        repository: &'repo Repository,
        branch: String,
        limits: SessionPendingLimits,
        require_branch: bool,
    ) -> Result<Self> {
        repository.check_storage_health()?;
        if repository.profile()? != RepositoryProfile::LocalDraft {
            return Err(Error::Invalid(
                "session owner requires local draft profile".into(),
            ));
        }
        let capabilities = repository.local_draft_capabilities()?;
        if require_branch {
            repository.head(&branch)?;
        } else {
            crate::draft::branch_name(&branch)?;
        }
        repository.check_local_draft_capabilities(capabilities)?;
        Ok(Self {
            repository,
            capabilities,
            branch,
            association: SessionAssociation(Arc::new(())),
            ledger: Arc::new(PendingLedger {
                usage: Mutex::new(SessionPendingUsage::default()),
                limits,
            }),
            retired: Cell::new(false),
        })
    }
    pub fn repository(&self) -> &'repo Repository {
        self.repository
    }
    pub fn capabilities(&self) -> LocalDraftCapabilities {
        self.capabilities
    }
    pub fn branch(&self) -> &str {
        &self.branch
    }
    pub fn association(&self) -> SessionAssociation {
        self.association.clone()
    }
    pub fn matches(&self, association: &SessionAssociation) -> bool {
        self.association.same_as(association)
    }
    /// Check storage health, sticky retirement and the complete captured native
    /// format. This is not a branch-head, immutable-model or authority check.
    pub fn ready(&self) -> Result<()> {
        if let Err(error) = self.repository.check_storage_health() {
            self.retire();
            return Err(error);
        }
        if self.is_retired() {
            return Err(Error::Invalid(
                "session owner requires verified reopening".into(),
            ));
        }
        match self.repository.profile() {
            Ok(RepositoryProfile::LocalDraft) => {}
            Ok(_) => {
                self.retire();
                return Err(Error::Invalid(
                    "session owner profile changed; reopening required".into(),
                ));
            }
            Err(error) => {
                self.retire();
                return Err(error);
            }
        }
        if let Err(error) = self
            .repository
            .check_local_draft_capabilities(self.capabilities)
        {
            self.retire();
            return Err(error);
        }
        Ok(())
    }
    pub fn retire(&self) {
        self.retired.set(true);
    }
    pub fn is_retired(&self) -> bool {
        self.retired.get()
    }
    /// Reserve retained storage without checking readiness. Callers preserve
    /// their operation-specific validation order and invoke ready separately.
    pub fn reserve(&self, bytes: usize) -> Result<SessionLease> {
        self.ledger.reserve(bytes)
    }
    /// Observe outstanding retention even after retirement. No health/head
    /// checks, writes, reservation or automatic cleanup are performed.
    pub fn pending(&self) -> Result<SessionPendingUsage> {
        self.ledger
            .usage
            .lock()
            .map(|usage| *usage)
            .map_err(|_| Error::Invalid("session pending ledger poisoned".into()))
    }
    /// Create a new ownership association using this exact captured format and
    /// shared pending pool. The adapter independently validates its historical
    /// model; sharing this owner does not share or mint that model evidence.
    pub fn related(&self) -> Result<SessionOwner<'repo>> {
        self.ready()?;
        self.repository.head(&self.branch)?;
        let mut branch = String::new();
        branch
            .try_reserve_exact(self.branch.len())
            .map_err(|_| Error::Limit("session related branch allocation"))?;
        branch.push_str(&self.branch);
        self.ready()?;
        Ok(Self {
            repository: self.repository,
            capabilities: self.capabilities,
            branch,
            association: SessionAssociation(Arc::new(())),
            ledger: Arc::clone(&self.ledger),
            retired: Cell::new(false),
        })
    }
    /// Diagnostic pool identity only, not preparation or publication authority.
    pub fn shares_pending_pool(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.ledger, &other.ledger)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, CommitRequest, ElementId, MaintenanceLimits, ProjectId, TransactionId};

    struct Fixture {
        repository: Repository,
        _directory: tempfile::TempDir,
    }
    impl Fixture {
        fn new() -> Self {
            let builder = tempfile::Builder::new();
            #[cfg(unix)]
            let mut builder = builder;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(std::fs::Permissions::from_mode(0o700));
            }
            let directory = builder.tempdir().unwrap();
            let repository = Repository::create(
                directory.path().join("repo"),
                ProjectId::from_bytes([187; 16]),
            )
            .unwrap();
            Self {
                repository,
                _directory: directory,
            }
        }
        fn owner(&self, max_leases: usize, max_bytes: usize) -> SessionOwner<'_> {
            SessionOwner::capture(
                &self.repository,
                "main".into(),
                SessionPendingLimits {
                    max_leases,
                    max_bytes,
                },
            )
            .unwrap()
        }
    }
    #[test]
    fn growing_a_lease_is_atomic_shared_and_released_after_owner_drop() {
        let f = Fixture::new();
        let owner = f.owner(2, 10);
        let related = owner.related().unwrap();
        let mut lease = owner.reserve(3).unwrap();
        let other = related.reserve(2).unwrap();
        lease.grow(5).unwrap();
        let full = SessionPendingUsage {
            leases: 2,
            bytes: 10,
        };
        assert_eq!(owner.pending().unwrap(), full);
        assert!(lease.grow(1).is_err());
        assert!(lease.grow(usize::MAX).is_err());
        assert_eq!(related.pending().unwrap(), full);
        lease.grow(0).unwrap();
        drop(owner);
        drop(lease);
        assert_eq!(
            related.pending().unwrap(),
            SessionPendingUsage {
                leases: 1,
                bytes: 2
            }
        );
        drop(other);
        assert_eq!(related.pending().unwrap(), SessionPendingUsage::default());
    }
    #[test]
    fn related_owner_rechecks_branch_presence_without_resetting_pending_usage() {
        let f = Fixture::new();
        assert!(matches!(
            SessionOwner::capture(
                &f.repository,
                "missing".into(),
                SessionPendingLimits::default()
            ),
            Err(Error::BranchMissing(_))
        ));
        // The existing empty branch is valid; absence is a different state.
        let owner = f.owner(2, 10);
        assert_eq!(f.repository.head("main").unwrap(), None);
        let lease = owner.reserve(4).unwrap();
        let usage = owner.pending().unwrap();
        let association = owner.association();
        let write = f.repository.db.begin_write().unwrap();
        write
            .open_table(crate::repository::REFS)
            .unwrap()
            .remove("main")
            .unwrap();
        write.commit().unwrap();
        let before = std::fs::read(f._directory.path().join("repo/repository.redb")).unwrap();
        // Ready is deliberately independent of head presence, but creating a
        // historical owner preserves the original branch-lookup guard.
        owner.ready().unwrap();
        assert!(matches!(owner.related(), Err(Error::BranchMissing(_))));
        assert_eq!(owner.pending().unwrap(), usage);
        assert!(owner.matches(&association));
        assert!(!owner.is_retired());
        assert_eq!(
            std::fs::read(f._directory.path().join("repo/repository.redb")).unwrap(),
            before
        );
        drop(lease);
        assert_eq!(owner.pending().unwrap(), SessionPendingUsage::default());
    }
    #[test]
    fn exact_caps_atomic_refusal_and_zero_limits_do_not_reset_usage() {
        let f = Fixture::new();
        let owner = f.owner(2, 10);
        let first = owner.reserve(4).unwrap();
        let second = owner.reserve(6).unwrap();
        let full = SessionPendingUsage {
            leases: 2,
            bytes: 10,
        };
        assert_eq!(owner.pending().unwrap(), full);
        assert!(matches!(owner.reserve(0), Err(Error::Limit(_))));
        assert_eq!(owner.pending().unwrap(), full);
        drop(second);
        assert!(matches!(owner.reserve(7), Err(Error::Limit(_))));
        assert_eq!(
            owner.pending().unwrap(),
            SessionPendingUsage {
                leases: 1,
                bytes: 4
            }
        );
        let replacement = owner.reserve(6).unwrap();
        drop(first);
        drop(replacement);
        assert_eq!(owner.pending().unwrap(), SessionPendingUsage::default());
        assert!(f.owner(0, 10).reserve(0).is_err());
        assert!(f.owner(1, 0).reserve(1).is_err());
        let zero = f.owner(1, 0);
        let empty = zero.reserve(0).unwrap();
        assert_eq!(
            zero.pending().unwrap(),
            SessionPendingUsage {
                leases: 1,
                bytes: 0
            }
        );
        drop(empty);
        let maximum = f.owner(2, usize::MAX);
        let huge = maximum.reserve(usize::MAX).unwrap();
        let before = maximum.pending().unwrap();
        assert!(maximum.reserve(1).is_err());
        assert_eq!(maximum.pending().unwrap(), before);
        drop(huge);
        assert_eq!(maximum.pending().unwrap(), SessionPendingUsage::default());
    }
    #[test]
    fn related_owners_have_new_associations_and_one_nonresettable_pool() {
        let f = Fixture::new();
        let owner = f.owner(2, 12);
        let related = owner.related().unwrap();
        let independent = f.owner(2, 12);
        assert_eq!(owner.capabilities(), related.capabilities());
        assert_eq!(owner.branch(), related.branch());
        assert!(std::ptr::eq(owner.repository(), related.repository()));
        assert!(owner.shares_pending_pool(&related));
        assert!(!owner.shares_pending_pool(&independent));
        let token = owner.association();
        assert!(owner.matches(&token));
        assert!(token.same_as(&token.clone()));
        assert!(!related.matches(&token));
        assert!(!independent.matches(&token));
        let a = owner.reserve(7).unwrap();
        let b = related.reserve(5).unwrap();
        assert_eq!(owner.pending().unwrap(), related.pending().unwrap());
        assert!(related.reserve(0).is_err());
        drop(a);
        assert!(owner.reserve(8).is_err());
        assert_eq!(
            related.pending().unwrap(),
            SessionPendingUsage {
                leases: 1,
                bytes: 5
            }
        );
        drop(b);
        assert_eq!(owner.pending().unwrap(), SessionPendingUsage::default());
        assert_eq!(
            independent.pending().unwrap(),
            SessionPendingUsage::default()
        );
    }
    #[test]
    fn reservation_outlives_all_owners_and_releases_its_pool() {
        let f = Fixture::new();
        let owner = f.owner(1, 9);
        let weak = Arc::downgrade(&owner.ledger);
        let lease = owner.reserve(9).unwrap();
        drop(owner);
        let pool = weak.upgrade().expect("lease retains its pool");
        assert_eq!(
            *pool.usage.lock().unwrap(),
            SessionPendingUsage {
                leases: 1,
                bytes: 9
            }
        );
        drop(pool);
        drop(lease);
        assert!(weak.upgrade().is_none());
    }
    #[test]
    fn poisoned_pool_refuses_new_work_but_drop_releases_existing_retention() {
        let f = Fixture::new();
        let owner = f.owner(2, 10);
        let lease = owner.reserve(6).unwrap();
        let ledger = Arc::clone(&owner.ledger);
        let result = std::panic::catch_unwind(move || {
            let _held = ledger.usage.lock().unwrap();
            panic!("test poisons pending ledger while retaining one lease");
        });
        assert!(result.is_err());
        assert!(owner.pending().is_err());
        assert!(owner.reserve(1).is_err());
        drop(lease);
        let usage = owner.ledger.usage.lock().unwrap_err().into_inner();
        assert_eq!(*usage, SessionPendingUsage::default());
        drop(usage);
        assert!(owner.reserve(0).is_err());
    }
    #[test]
    fn full_capability_drift_and_explicit_retirement_are_sticky_not_head_guards() {
        let f = Fixture::new();
        let owner = f.owner(2, 10);
        let request = CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([188; 16]),
            expected_head: None,
            changes: vec![Change {
                element: ElementId::from_bytes([189; 16]),
                expected: None,
                value: Some(vec![1]),
            }],
            message: "Session ownership is not a head guard".into(),
        };
        f.repository.commit(&request).unwrap();
        owner.ready().unwrap();
        assert!(!owner.is_retired());
        let lease = owner.reserve(3).unwrap();
        f.repository
            .upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        assert!(owner.ready().is_err());
        assert!(owner.is_retired());
        assert!(owner.related().is_err());
        assert_eq!(
            owner.pending().unwrap(),
            SessionPendingUsage {
                leases: 1,
                bytes: 3
            }
        );
        let fresh = f.owner(2, 10);
        fresh.ready().unwrap();
        assert_ne!(owner.capabilities(), fresh.capabilities());
        assert!(!fresh.matches(&owner.association()));
        assert!(owner.ready().is_err());
        drop(lease);
        assert_eq!(owner.pending().unwrap(), SessionPendingUsage::default());
        fresh.retire();
        assert!(fresh.ready().is_err());
        // The primitive reservation intentionally has no implicit readiness.
        let retained = fresh.reserve(2).unwrap();
        assert_eq!(
            fresh.pending().unwrap(),
            SessionPendingUsage {
                leases: 1,
                bytes: 2
            }
        );
        drop(retained);
    }
}
