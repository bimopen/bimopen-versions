// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Stable logical branch advertisements and offline, unattributed replica union.
//!
//! Transfer checksums identify exact bytes. They authenticate neither origins
//! nor branch ownership, and are never used to recursively rename references.
use bimv_core::{BranchId, ContentId, Error, NodeId, ProjectId, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[cfg(all(feature = "native", not(target_family = "wasm")))]
mod bundle;
#[cfg(all(feature = "native", not(target_family = "wasm")))]
mod catalog;
#[cfg(all(feature = "native", not(target_family = "wasm")))]
pub mod transfer;
#[cfg(all(feature = "native", not(target_family = "wasm")))]
pub use bundle::{BundleReport, StagedBundle, stage_bundle, write_bundle};
#[cfg(all(feature = "native", not(target_family = "wasm")))]
pub use catalog::{
    AdvertisementPage, BranchObservation, CatalogStatus, ImportReport, ImportRequest,
    PublishBatchReport, PublishReport, PublishRequest, catalog_status, export, import, initialize,
    list, publish, publish_batch,
};

pub const CATALOG_BRANCH: &str = "exchange/catalog";

/// An immutable observation of a named branch, not an authenticated assertion of
/// ownership or the latest head. Divergent observations coexist in the catalog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Advertisement {
    pub project: ProjectId,
    pub origin: NodeId,
    pub branch: BranchId,
    pub name: String,
    pub head: Option<ContentId>,
}
impl Advertisement {
    pub fn validate(&self) -> Result<()> {
        valid_name(&self.name)?;
        if reserved_name(&self.name) {
            return Err(Error::Invalid(
                "implementation references cannot be published".into(),
            ));
        }
        if self.branch != branch_identity(self.project, self.origin, &self.name) {
            return Err(Error::Integrity(
                "advertisement branch identity mismatch".into(),
            ));
        }
        Ok(())
    }
    pub fn id(&self) -> ContentId {
        let mut hash = Sha256::new();
        hash.update(b"bimv/exchange/advertisement/v1\0");
        hash.update(self.project.as_bytes());
        hash.update(self.origin.as_bytes());
        hash.update(self.branch.as_bytes());
        hash.update((self.name.len() as u64).to_be_bytes());
        hash.update(self.name.as_bytes());
        hash.update([u8::from(self.head.is_some())]);
        if let Some(head) = self.head {
            hash.update(head.as_bytes());
        }
        ContentId::from_bytes(hash.finalize().into())
    }
}
/// Version-1 branch identity is an origin/name pair. A rename is a new identity;
/// the label is not proof that the publisher controls that origin.
pub fn branch_identity(project: ProjectId, origin: NodeId, name: &str) -> BranchId {
    let mut hash = Sha256::new();
    hash.update(b"bimv/exchange/branch/v1\0");
    hash.update(project.as_bytes());
    hash.update(origin.as_bytes());
    hash.update((name.len() as u64).to_be_bytes());
    hash.update(name.as_bytes());
    let digest = hash.finalize();
    BranchId::from_bytes(digest[..16].try_into().expect("fixed digest length"))
}
pub fn tracking_ref(id: ContentId) -> String {
    format!("received/{id}")
}
fn reserved_name(name: &str) -> bool {
    name == "exchange"
        || name.starts_with("exchange/")
        || name == "received"
        || name.starts_with("received/")
}
fn valid_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-/.".contains(&c))
        || name
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(Error::Invalid(
            "branch requires a portable nonempty name".into(),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
pub struct CatalogLimits {
    pub max_advertisements: usize,
    pub max_catalog_bytes: usize,
    pub max_record_bytes: usize,
    /// Cumulative catalog revision and record visits per typed history audit.
    pub max_history_work: usize,
}
impl Default for CatalogLimits {
    fn default() -> Self {
        Self {
            max_advertisements: 10_000,
            max_catalog_bytes: 32 << 20,
            max_record_bytes: 2048,
            max_history_work: 100_000,
        }
    }
}
#[cfg(all(feature = "native", not(target_family = "wasm")))]
#[derive(Clone, Copy, Debug)]
pub struct ExchangeLimits {
    pub catalog: CatalogLimits,
    pub maintenance: bimv_core::MaintenanceLimits,
    pub max_bundle_bytes: u64,
    pub max_metadata_bytes: usize,
}
#[cfg(all(feature = "native", not(target_family = "wasm")))]
impl Default for ExchangeLimits {
    fn default() -> Self {
        Self {
            catalog: CatalogLimits::default(),
            maintenance: bimv_core::MaintenanceLimits::default(),
            max_bundle_bytes: 8 << 30,
            max_metadata_bytes: 32 << 20,
        }
    }
}
#[cfg(all(feature = "native", not(target_family = "wasm")))]
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BundleHeader {
    pub(crate) profile: u16,
    pub(crate) project: ProjectId,
    pub(crate) advertisements: Vec<Advertisement>,
    pub(crate) payload_bytes: u64,
    pub(crate) backup_snapshot: ContentId,
}
#[cfg(all(feature = "native", not(target_family = "wasm")))]
impl BundleHeader {
    pub(crate) fn validate(&self, limits: ExchangeLimits) -> Result<()> {
        if !matches!(self.profile, 1..=3) {
            return Err(Error::Invalid("unsupported exchange profile".into()));
        }
        if self.advertisements.len() > limits.catalog.max_advertisements {
            return Err(Error::Limit("advertisement count"));
        }
        if self.payload_bytes > limits.maintenance.max_bytes
            || self.payload_bytes > limits.max_bundle_bytes
        {
            return Err(Error::Limit("exchange payload bytes"));
        }
        let mut last = None;
        for ad in &self.advertisements {
            ad.validate()?;
            if ad.project != self.project {
                return Err(Error::Integrity("advertisement project mismatch".into()));
            }
            let id = ad.id();
            if last.is_some_and(|previous| previous >= id) {
                return Err(Error::Integrity(
                    "advertisements must be unique and sorted".into(),
                ));
            }
            last = Some(id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ad() -> Advertisement {
        let project = ProjectId::from_bytes([1; 16]);
        let origin = NodeId::from_bytes([2; 16]);
        Advertisement {
            project,
            origin,
            branch: branch_identity(project, origin, "main"),
            name: "main".into(),
            head: None,
        }
    }
    #[test]
    fn stable_identity_binds_origin_name_and_observed_head() {
        let a = ad();
        a.validate().unwrap();
        let mut b = a.clone();
        b.head = Some(ContentId::hash(b"revision"));
        assert_ne!(a.id(), b.id());
        assert_eq!(a.branch, b.branch);
        assert_eq!(tracking_ref(a.id()).len(), 73);
        b.origin = NodeId::from_bytes([9; 16]);
        assert!(b.validate().is_err());
    }
    #[test]
    fn portable_names_and_reserved_refs_fail_closed() {
        for name in [
            "",
            "../main",
            "main//sub",
            "exchange/catalog",
            "received/foo",
            "some branch",
        ] {
            let mut a = ad();
            a.name = name.into();
            a.branch = branch_identity(a.project, a.origin, name);
            assert!(a.validate().is_err());
        }
        let mut a = ad();
        a.name = "x".repeat(128);
        a.branch = branch_identity(a.project, a.origin, &a.name);
        a.validate().unwrap();
        a.name.push('x');
        a.branch = branch_identity(a.project, a.origin, &a.name);
        assert!(a.validate().is_err());
    }
}
