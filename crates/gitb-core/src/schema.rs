// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact native format families. Unknown or partial inventories fail closed.
use crate::{
    Error, Result,
    repository::{FORMAT, FORMAT_V2, FORMAT_V3, FORMAT_V4, META},
};
use redb::{ReadTransaction, ReadableTable, ReadableTableMetadata, TableHandle};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Profile {
    Draft,
    Journal,
    Realization,
    CredentialLifecycle,
}
impl Profile {
    pub(crate) fn has_journal(self) -> bool {
        self != Self::Draft
    }
    pub(crate) fn has_realizations(self) -> bool {
        matches!(self, Self::Realization | Self::CredentialLifecycle)
    }
    pub(crate) fn has_credential_lifecycle(self) -> bool {
        self == Self::CredentialLifecycle
    }
    pub(crate) fn tables(self) -> &'static [&'static str] {
        match self {
            Self::Draft => &["branches", "metadata", "objects", "transactions"],
            Self::Journal => &[
                "authority_actions",
                "authority_anchors",
                "authority_controls",
                "branches",
                "metadata",
                "objects",
                "transactions",
            ],
            Self::Realization => &[
                "authority_actions",
                "authority_anchors",
                "authority_controls",
                "branch_identities",
                "branches",
                "edit_descriptors",
                "edit_realizations",
                "edit_resources",
                "metadata",
                "objects",
                "realization_transactions",
                "transactions",
            ],
            Self::CredentialLifecycle => &[
                "authority_actions",
                "authority_anchors",
                "authority_controls",
                "branch_identities",
                "branches",
                "edit_descriptors",
                "edit_realizations",
                "edit_resources",
                "enrollment_challenges",
                "metadata",
                "objects",
                "project_credentials",
                "realization_transactions",
                "transactions",
            ],
        }
    }
}
macro_rules! profile_check {
    ($tx:expr) => {{
        let metadata = $tx.open_table(META)?;
        if !matches!(metadata.len()?, 2 | 3)
            || metadata
                .get("project")?
                .is_none_or(|v| v.value().len() != 16)
        {
            return Err(Error::Integrity("invalid repository metadata".into()));
        }
        let marker = metadata
            .get("format")?
            .ok_or_else(|| Error::Integrity("missing repository format".into()))?;
        match metadata.get("storage")? {
            Some(value) if metadata.len()? == 3 => {
                let floor = crate::storage_floor::Floor::decode(value.value())?;
                if metadata
                    .get("project")?
                    .is_none_or(|project| project.value() != floor.project.as_bytes())
                    || marker.value() != floor.logical_profile.as_bytes()
                {
                    return Err(Error::Integrity(
                        "protected storage metadata mismatch".into(),
                    ));
                }
            }
            None if metadata.len()? == 2 => {}
            _ => {
                return Err(Error::Integrity(
                    "invalid storage metadata inventory".into(),
                ));
            }
        }
        let profile = match marker.value() {
            f if f == FORMAT => Profile::Draft,
            f if f == FORMAT_V2 => Profile::Journal,
            f if f == FORMAT_V3 => Profile::Realization,
            f if f == FORMAT_V4 => Profile::CredentialLifecycle,
            _ => return Err(Error::Integrity("unsupported repository format".into())),
        };
        let mut names = $tx
            .list_tables()?
            .map(|table| table.name().to_owned())
            .collect::<Vec<_>>();
        names.sort();
        if names != profile.tables() || $tx.list_multimap_tables()?.next().is_some() {
            return Err(Error::Integrity(
                "repository table inventory does not match its format".into(),
            ));
        }
        profile
    }};
}
pub(crate) fn read_profile(tx: &ReadTransaction) -> Result<Profile> {
    Ok(profile_check!(tx))
}
pub(crate) fn write_profile(tx: &crate::native_write::NativeWrite) -> Result<Profile> {
    Ok(profile_check!(tx))
}
