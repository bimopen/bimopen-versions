// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::StagedInventoryPack;
use crate::{
    ContentId, MaintenanceLimits, ProjectId, Receipt, Repository, Result, VerificationReport,
};
use std::path::Path;

/// Restricted writer for an existing protected native inventory repository.
///
/// The handle owns its native repository without exposing its generic
/// operations. Use a separate read-only inventory snapshot for browsing.
pub struct InventoryRepository {
    repository: Repository,
}

impl InventoryRepository {
    /// Open an existing protected inventory repository at its exact profile.
    /// This operation is not a profile migration.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            repository: Repository::open_inventory_handle(path.as_ref())?,
        })
    }

    /// Return the logical project identity of this protected repository.
    pub fn project(&self) -> ProjectId {
        self.repository.project()
    }

    /// Create a new working branch at an exact retained inventory revision.
    pub fn create_branch(
        &self,
        branch: &str,
        from: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<VerificationReport> {
        self.repository
            .set_inventory_branch(branch, None, from, limits)
    }

    /// Advance an existing branch only from the expected strict ancestor.
    /// The target and its entire closure must already be present locally.
    pub fn fast_forward(
        &self,
        branch: &str,
        base: ContentId,
        head: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<Receipt> {
        self.repository
            .set_inventory_branch(branch, Some(base), head, limits)?;
        Ok(super::native_publish::retained_receipt(head))
    }

    /// Verify and apply an exact staged advance to a local inventory branch.
    ///
    /// The caller retains ownership of the staged pack. Its frames are
    /// provisional until the guarded writer verifies the closure and durably
    /// publishes the branch and its receipt.
    pub fn apply_pack(
        &self,
        branch: &str,
        staged: &StagedInventoryPack,
        limits: MaintenanceLimits,
    ) -> Result<Receipt> {
        self.repository
            .publish_native_inventory_advance(branch, staged, limits)
    }

    /// Retain the incoming revision under its content-addressed received
    /// reference, even if a local working branch has advanced independently.
    pub fn receive_pack(
        &self,
        staged: &StagedInventoryPack,
        limits: MaintenanceLimits,
    ) -> Result<(String, Receipt)> {
        self.repository.receive_native_inventory(staged, limits)
    }

    /// Apply an ancestry range and all its receipts atomically.
    pub fn apply_range(
        &self,
        branch: &str,
        staged: &StagedInventoryPack,
        limits: MaintenanceLimits,
    ) -> Result<Receipt> {
        self.repository
            .publish_inventory_range(branch, staged, limits, false)
    }

    /// Keep an ancestry range on its own received reference.
    pub fn receive_range(
        &self,
        staged: &StagedInventoryPack,
        limits: MaintenanceLimits,
    ) -> Result<(String, Receipt)> {
        let branch = format!("received/closure/{}", staged.endpoints().head);
        let receipt = self
            .repository
            .publish_inventory_range(&branch, staged, limits, true)?;
        Ok((branch, receipt))
    }
}
