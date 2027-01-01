// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact native format families. Unknown or partial inventories fail closed.
use crate::{
    Error, Result,
    repository::{FORMAT, FORMAT_V2, FORMAT_V3, FORMAT_V4, META},
};
use redb::{ReadTransaction, ReadableTable, ReadableTableMetadata, TableDefinition, TableHandle};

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
    RefDraft,
    RefJournal,
    RefRealization,
    RefCredentialLifecycle,
    InventoryDraft,
}
pub(crate) const FORMAT_DAG_DRAFT: &[u8] = b"bimv-local-draft-dag-v5";
pub(crate) const FORMAT_DAG_JOURNAL: &[u8] = b"bimv-authority-journal-dag-v5";
pub(crate) const FORMAT_DAG_REALIZATION: &[u8] = b"bimv-signed-realization-dag-v5";
pub(crate) const FORMAT_DAG_LIFECYCLE: &[u8] = b"bimv-credential-lifecycle-dag-v5";
/// Explicit reference-event storage, preserved by every native lifecycle handler.
pub(crate) const REF_EVENTS_NAME: &str = "ref_events";
pub(crate) const REF_EVENTS: TableDefinition<&[u8], &[u8]> = TableDefinition::new(REF_EVENTS_NAME);
pub(crate) const FORMAT_REF_DRAFT: &[u8] = b"bimv-local-draft-dag-ref-events-v6";
pub(crate) const FORMAT_REF_JOURNAL: &[u8] = b"bimv-authority-journal-dag-ref-events-v6";
pub(crate) const FORMAT_REF_REALIZATION: &[u8] = b"bimv-signed-realization-dag-ref-events-v6";
pub(crate) const FORMAT_REF_LIFECYCLE: &[u8] = b"bimv-credential-lifecycle-dag-ref-events-v6";
const FORMAT_INVENTORY_DRAFT: &[u8] = b"bimv-local-draft-project-inventory-v7";
impl Profile {
    /// Stable base role, kept distinct from revision-graph capability.
    pub(crate) fn base(self) -> Self {
        match self {
            Self::DagDraft | Self::RefDraft | Self::InventoryDraft => Self::Draft,
            Self::DagJournal | Self::RefJournal => Self::Journal,
            Self::DagRealization | Self::RefRealization => Self::Realization,
            Self::DagCredentialLifecycle | Self::RefCredentialLifecycle => {
                Self::CredentialLifecycle
            }
            linear => linear,
        }
    }
    pub(crate) fn has_dag(self) -> bool {
        self.base() != self
    }
    pub(crate) fn has_ref_events(self) -> bool {
        matches!(
            self,
            Self::RefDraft
                | Self::RefJournal
                | Self::RefRealization
                | Self::RefCredentialLifecycle
                | Self::InventoryDraft
        )
    }
    pub(crate) fn with_ref_events(self) -> Result<Self> {
        if self.has_ref_events() {
            return Ok(self);
        }
        if !self.has_dag() {
            return Err(Error::Invalid(
                "reference events require explicit DAG capability".into(),
            ));
        }
        Ok(match self.base() {
            Self::Draft => Self::RefDraft,
            Self::Journal => Self::RefJournal,
            Self::Realization => Self::RefRealization,
            Self::CredentialLifecycle => Self::RefCredentialLifecycle,
            _ => unreachable!("base role is linear"),
        })
    }
    /// Ordinary repository entry points require complete support for the
    /// recognized format, including its writer, backup and recovery paths.
    pub(crate) fn require_operational(self) -> Result<Self> {
        if self == Self::InventoryDraft {
            return Err(Error::Integrity(
                "project inventory repository profile is not operational".into(),
            ));
        }
        Ok(self)
    }
    pub(crate) fn with_dag(self) -> Self {
        if self.has_ref_events() {
            return self;
        }
        match self.base() {
            Self::Draft => Self::DagDraft,
            Self::Journal => Self::DagJournal,
            Self::Realization => Self::DagRealization,
            Self::CredentialLifecycle => Self::DagCredentialLifecycle,
            _ => unreachable!("base role is linear"),
        }
    }
    pub(crate) fn with_base(self, base: Self) -> Self {
        if self == Self::InventoryDraft {
            return self;
        }
        if self.has_ref_events() {
            return match base.base() {
                Self::Draft => Self::RefDraft,
                Self::Journal => Self::RefJournal,
                Self::Realization => Self::RefRealization,
                Self::CredentialLifecycle => Self::RefCredentialLifecycle,
                _ => unreachable!("base role is linear"),
            };
        }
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
            Self::RefDraft => FORMAT_REF_DRAFT,
            Self::RefJournal => FORMAT_REF_JOURNAL,
            Self::RefRealization => FORMAT_REF_REALIZATION,
            Self::RefCredentialLifecycle => FORMAT_REF_LIFECYCLE,
            Self::InventoryDraft => FORMAT_INVENTORY_DRAFT,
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
        if marker == FORMAT_INVENTORY_DRAFT {
            return Ok(Self::InventoryDraft);
        }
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
        for dag in [
            Self::DagDraft,
            Self::DagJournal,
            Self::DagRealization,
            Self::DagCredentialLifecycle,
        ] {
            let profile = dag.with_ref_events()?;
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
            Self::RefCredentialLifecycle => &[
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
                REF_EVENTS_NAME,
                "transactions",
            ],
            Self::RefRealization => &[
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
                REF_EVENTS_NAME,
                "transactions",
            ],
            Self::RefJournal => &[
                "authority_actions",
                "authority_anchors",
                "authority_controls",
                "branches",
                "metadata",
                "objects",
                REF_EVENTS_NAME,
                "transactions",
            ],
            Self::RefDraft | Self::InventoryDraft => &[
                "branches",
                "metadata",
                "objects",
                REF_EVENTS_NAME,
                "transactions",
            ],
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
        if marker.value().starts_with(b"gitb-") {
            return Err(Error::Integrity(
                "legacy GitB repositories cannot be opened by BIMopen Versions".into(),
            ));
        }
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
    read_verification_profile(tx)?.require_operational()
}

/// Read an exact recognized profile for closure verification. Operational
/// readers and writers must still check that the profile is enabled.
pub(crate) fn read_verification_profile(tx: &ReadTransaction) -> Result<Profile> {
    Ok(profile_check!(tx))
}

pub(crate) fn write_profile(tx: &crate::native_write::NativeWrite) -> Result<Profile> {
    write_verification_profile(tx)?.require_operational()
}

pub(crate) fn write_verification_profile(tx: &crate::native_write::NativeWrite) -> Result<Profile> {
    Ok(profile_check!(tx))
}

#[cfg(test)]
mod staged_reference_tests {
    use super::*;
    const BASES: [Profile; 4] = [
        Profile::Draft,
        Profile::Journal,
        Profile::Realization,
        Profile::CredentialLifecycle,
    ];
    #[test]
    fn inventory_marker_is_recognized_but_remains_closed_to_normal_open() {
        let profile = Profile::from_marker(FORMAT_INVENTORY_DRAFT).unwrap();
        assert_eq!(profile, Profile::InventoryDraft);
        assert!(profile.has_dag() && profile.has_ref_events());
        assert_eq!(profile.tables(), Profile::RefDraft.tables());
        assert!(profile.require_operational().is_err());
    }

    #[test]
    fn all_twelve_markers_are_exact_and_old_families_keep_their_inventories() {
        let old = [
            (Profile::Draft, b"bimv-local-draft-v1".as_slice(), 4),
            (Profile::Journal, b"bimv-authority-journal-v2".as_slice(), 7),
            (
                Profile::Realization,
                b"bimv-signed-realization-v3".as_slice(),
                12,
            ),
            (
                Profile::CredentialLifecycle,
                b"bimv-credential-lifecycle-v4".as_slice(),
                14,
            ),
            (Profile::DagDraft, b"bimv-local-draft-dag-v5".as_slice(), 4),
            (
                Profile::DagJournal,
                b"bimv-authority-journal-dag-v5".as_slice(),
                7,
            ),
            (
                Profile::DagRealization,
                b"bimv-signed-realization-dag-v5".as_slice(),
                12,
            ),
            (
                Profile::DagCredentialLifecycle,
                b"bimv-credential-lifecycle-dag-v5".as_slice(),
                14,
            ),
        ];
        let mut markers = std::collections::BTreeSet::new();
        for (profile, marker, count) in old {
            assert_eq!(profile.marker(), marker);
            assert_eq!(Profile::from_marker(marker).unwrap(), profile);
            assert_eq!(profile.tables().len(), count);
            assert!(!profile.tables().contains(&REF_EVENTS_NAME));
            assert_eq!(profile.require_operational().unwrap(), profile);
            assert!(markers.insert(marker.to_vec()));
        }
        assert_eq!(REF_EVENTS.name(), REF_EVENTS_NAME);
        for (base, count) in BASES.into_iter().zip([5, 8, 13, 15]) {
            let profile = base.with_dag().with_ref_events().unwrap();
            assert!(markers.insert(profile.marker().to_vec()));
            assert_eq!(Profile::from_marker(profile.marker()).unwrap(), profile);
            assert_eq!(profile.tables().len(), count);
            assert!(profile.tables().windows(2).all(|pair| pair[0] < pair[1]));
            let without: Vec<_> = profile
                .tables()
                .iter()
                .copied()
                .filter(|name| *name != REF_EVENTS_NAME)
                .collect();
            assert_eq!(without, base.tables());
            assert_eq!(profile.base_tag(), base.base_tag());
            assert_eq!(profile.require_operational().unwrap(), profile);
            let mut malformed = profile.marker().to_vec();
            malformed.push(0);
            assert!(Profile::from_marker(&malformed).is_err());
        }
        assert_eq!(markers.len(), 12);
    }
    #[test]
    fn capability_conversions_preserve_ref_events_across_every_role() {
        for base in BASES {
            assert!(
                base.with_ref_events().is_err(),
                "the DAG transition is explicit"
            );
            let dag = base.with_dag();
            let reference = dag.with_ref_events().unwrap();
            assert!(reference.has_dag() && reference.has_ref_events());
            assert_eq!(reference.base(), base);
            assert_eq!(reference.with_dag(), reference);
            assert_eq!(reference.with_ref_events().unwrap(), reference);
            for next in BASES {
                let upgraded = reference.with_base(next);
                assert_eq!(upgraded, next.with_dag().with_ref_events().unwrap());
                assert_eq!(upgraded.with_dag(), upgraded);
                assert!(upgraded.has_ref_events());
                assert_eq!(upgraded.has_journal(), next.has_journal());
                assert_eq!(upgraded.has_realizations(), next.has_realizations());
                assert_eq!(
                    upgraded.has_credential_lifecycle(),
                    next.has_credential_lifecycle()
                );
                assert!(!dag.with_base(next).has_ref_events());
                assert!(!base.with_base(next).has_ref_events());
            }
        }
    }
}
