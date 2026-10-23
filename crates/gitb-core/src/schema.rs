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
    DagDraft,
    DagJournal,
    DagRealization,
    DagCredentialLifecycle,
}
pub(crate) const FORMAT_DAG_DRAFT: &[u8] = b"gitb-local-draft-dag-v5";
pub(crate) const FORMAT_DAG_JOURNAL: &[u8] = b"gitb-authority-journal-dag-v5";
pub(crate) const FORMAT_DAG_REALIZATION: &[u8] = b"gitb-signed-realization-dag-v5";
pub(crate) const FORMAT_DAG_LIFECYCLE: &[u8] = b"gitb-credential-lifecycle-dag-v5";
impl Profile {
    /// Stable base role, kept distinct from revision-graph capability.
    pub(crate) fn base(self) -> Self {
        match self {
            Self::DagDraft => Self::Draft,
            Self::DagJournal => Self::Journal,
            Self::DagRealization => Self::Realization,
            Self::DagCredentialLifecycle => Self::CredentialLifecycle,
            linear => linear,
        }
    }
    pub(crate) fn has_dag(self) -> bool {
        self.base() != self
    }
    pub(crate) fn with_dag(self) -> Self {
        match self.base() {
            Self::Draft => Self::DagDraft,
            Self::Journal => Self::DagJournal,
            Self::Realization => Self::DagRealization,
            Self::CredentialLifecycle => Self::DagCredentialLifecycle,
            _ => unreachable!("base role is linear"),
        }
    }
    pub(crate) fn with_base(self, base: Self) -> Self {
        if self.has_dag() {
            base.with_dag()
        } else {
            base.base()
        }
    }
    pub(crate) fn marker(self) -> &'static [u8] {
        match self {
            Self::Draft => FORMAT,
            Self::Journal => FORMAT_V2,
            Self::Realization => FORMAT_V3,
            Self::CredentialLifecycle => FORMAT_V4,
            Self::DagDraft => FORMAT_DAG_DRAFT,
            Self::DagJournal => FORMAT_DAG_JOURNAL,
            Self::DagRealization => FORMAT_DAG_REALIZATION,
            Self::DagCredentialLifecycle => FORMAT_DAG_LIFECYCLE,
        }
    }
    pub(crate) fn base_tag(self) -> u8 {
        match self.base() {
            Self::Draft => 1,
            Self::Journal => 2,
            Self::Realization => 3,
            Self::CredentialLifecycle => 4,
            _ => unreachable!("base role is linear"),
        }
    }
    pub(crate) fn dag_from_tag(tag: u8) -> Result<Self> {
        match tag {
            1 => Ok(Self::DagDraft),
            2 => Ok(Self::DagJournal),
            3 => Ok(Self::DagRealization),
            4 => Ok(Self::DagCredentialLifecycle),
            _ => Err(Error::Integrity("unsupported DAG base capability".into())),
        }
    }
    pub(crate) fn from_marker(marker: &[u8]) -> Result<Self> {
        for profile in [
            Self::Draft,
            Self::Journal,
            Self::Realization,
            Self::CredentialLifecycle,
            Self::DagDraft,
            Self::DagJournal,
            Self::DagRealization,
            Self::DagCredentialLifecycle,
        ] {
            if marker == profile.marker() {
                return Ok(profile);
            }
        }
        Err(Error::Integrity("unsupported repository format".into()))
    }
    pub(crate) fn has_journal(self) -> bool {
        self.base() != Self::Draft
    }
    pub(crate) fn has_realizations(self) -> bool {
        matches!(self.base(), Self::Realization | Self::CredentialLifecycle)
    }
    pub(crate) fn has_credential_lifecycle(self) -> bool {
        self.base() == Self::CredentialLifecycle
    }
    pub(crate) fn tables(self) -> &'static [&'static str] {
        match self {
            Self::Draft | Self::DagDraft => &["branches", "metadata", "objects", "transactions"],
            Self::Journal | Self::DagJournal => &[
                "authority_actions",
                "authority_anchors",
                "authority_controls",
                "branches",
                "metadata",
                "objects",
                "transactions",
            ],
            Self::Realization | Self::DagRealization => &[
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
            Self::CredentialLifecycle | Self::DagCredentialLifecycle => &[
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
        let profile = Profile::from_marker(marker.value())?;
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
