// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native compatibility policies for the single candidate preparation engine.
//! These are borrowed in-memory inputs, not a new workflow or persisted codec.
use super::*;

pub(super) enum Resolutions<'a> {
    Legacy(&'a [MergeResolution]),
    Edited(&'a [RecordResolution]),
}
impl Resolutions<'_> {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Legacy(rows) => rows.len(),
            Self::Edited(rows) => rows.len(),
        }
    }
    pub(super) fn charge_metadata(
        &self,
        preview: &PreparedNativeIntegration,
        used: usize,
    ) -> Result<usize> {
        // Keep the existing family-specific logical units and charge order.
        // The two real map layouts below do not widen legacy retained entries.
        let (factor, width) = match self {
            Self::Legacy(_) => (1, size_of::<crate::merge::ResolutionChoice>()),
            Self::Edited(_) => (2, size_of::<RecordResolutionChoice>()),
        };
        let all = preview
            .plan
            .conflicts
            .len()
            .checked_mul(size_of::<ContentId>() * factor)
            .ok_or(Error::Limit("integration resolution metadata"))?;
        let supplied = self
            .len()
            .checked_mul(size_of::<ContentId>() * 2 + width)
            .ok_or(Error::Limit("integration resolution metadata"))?;
        let used = add(
            used,
            add(all, supplied, "integration resolution metadata")?,
            "integration candidate bytes",
        )?;
        match self {
            Self::Legacy(_) => Ok(used),
            Self::Edited(rows) => add(
                used,
                preview.record_resolution_bytes(rows)?,
                "integration candidate bytes",
            ),
        }
    }
}
impl<'a> Resolutions<'a> {
    pub(super) fn checked_map(self, preview: &PreparedNativeIntegration) -> Result<Choices<'a>> {
        match self {
            Self::Legacy(rows) => {
                delta_merge::validate_resolutions(&preview.plan, rows)?;
                Ok(Choices::Legacy(
                    rows.iter().map(|row| (row.conflict, row.choice)).collect(),
                ))
            }
            Self::Edited(rows) => {
                preview.validate_record_resolutions(rows)?;
                Ok(Choices::Edited(
                    rows.iter().map(|row| (row.conflict, &row.choice)).collect(),
                ))
            }
        }
    }
}
pub(super) enum Choices<'a> {
    Legacy(BTreeMap<ContentId, crate::merge::ResolutionChoice>),
    Edited(BTreeMap<ContentId, &'a RecordResolutionChoice>),
}
pub(super) enum Selection<'a> {
    Unchanged,
    Changed(Option<SelectedRecord<'a>>),
}
impl Choices<'_> {
    pub(super) fn selected<'a>(
        &'a self,
        row: &'a LogicalRow,
        conflict: Option<ContentId>,
    ) -> Result<Selection<'a>> {
        let chosen = match self {
            Self::Legacy(choices) => {
                let choice = conflict.and_then(|id| choices.get(&id).copied());
                let selected = delta_merge::selected(&row.versions, choice)?;
                // Retain the original summary equality gate before lookup.
                // Edited inputs instead compare actual key/raw bytes below.
                if selected == row.versions.ours.as_ref() {
                    return Ok(Selection::Unchanged);
                }
                selected_stored(row, selected)?.map(SelectedRecord::Stored)
            }
            Self::Edited(choices) => {
                let choice = conflict.and_then(|id| choices.get(&id).copied());
                let selected = selected_record(row, choice)?;
                if match (selected.as_ref(), row.values[1].as_ref()) {
                    (None, None) => true,
                    (Some(selected), Some(old)) => {
                        selected.key() == &old.key && selected.raw() == old.value.raw()
                    }
                    _ => false,
                } {
                    return Ok(Selection::Unchanged);
                }
                selected
            }
        };
        Ok(Selection::Changed(chosen))
    }
    pub(super) fn commitment(
        &self,
        preview: &PreparedNativeIntegration,
        bytes: Vec<u8>,
    ) -> Result<ContentId> {
        let mut hash = Sha256::new();
        hash.update(match self {
            Self::Legacy(_) => b"bimv/bimopen-integration-candidate-request/v2\0".as_slice(),
            Self::Edited(_) => b"bimv/bimopen-record-candidate-request/v4\0".as_slice(),
        });
        hash.update(preview.base.project.as_bytes());
        hash.update(preview.plan.id.as_bytes());
        hash.update(preview.ours.revision.as_bytes());
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
        if let Self::Edited(choices) = self {
            // Original sorted alternatives stay bound, even for equal outputs.
            // Stream through the old JSON codec without a second payload copy.
            for (conflict, choice) in choices {
                hash.update(conflict.as_bytes());
                serde_json::to_writer(HashWriter(&mut hash), choice)
                    .map_err(|_| Error::Invalid("integration choice commitment"))?;
            }
        }
        Ok(ContentId::from_bytes(hash.finalize().into()))
    }
}
