// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private historical choice/codec policies, not a new persisted profile.
use super::*;
use crate::{merge::MergeResolution, reference_index::PreparedIndex, resolution::RecordResolution};
pub(crate) trait Policy {
    type Resolution: Clone;
    const ADAPTER_PROFILE: u16;
    const DECISION_PROFILE: u16;
    const MAX_CHOICES: usize;
    const MAX_PAYLOAD_BYTES: usize;
    fn encoded_len(rows: &[Self::Resolution]) -> Result<usize>;
    fn encode(plan: ContentId, rows: &[Self::Resolution]) -> Result<Vec<u8>>;
    fn decode(
        bytes: &[u8],
        choices: usize,
        limit: usize,
    ) -> Result<(ContentId, Vec<Self::Resolution>)>;
    fn inspect_payload(bytes: &[u8], max_choices: usize) -> Result<(ContentId, usize)>;
    fn context_commitment(
        genesis: ContentId,
        context: &RebaseStepContext,
        bytes: &[u8],
    ) -> Result<ContentId>;
    fn conflict(row: &Self::Resolution) -> ContentId;
    fn validate(preview: &PreparedNativeIntegration, rows: &[Self::Resolution]) -> Result<()>;
    fn decision_staging(bytes: usize, count: usize, conflicts: usize) -> Result<usize>;
    fn validation_staging(conflicts: usize, count: usize) -> Result<usize>;
    fn candidate(
        preview: &PreparedNativeIntegration,
        session: &NativeEditSession<'_>,
        rows: &[Self::Resolution],
        transaction: TransactionId,
        message: &str,
        mapped: Option<&MappedRebaseIndex>,
    ) -> Result<(RebaseIntegrationCandidate, Option<PreparedIndex>)>;
}

pub(crate) struct Legacy;
impl Policy for Legacy {
    type Resolution = MergeResolution;
    const ADAPTER_PROFILE: u16 = crate::rebase::NATIVE_REBASE_ADAPTER_PROFILE;
    const DECISION_PROFILE: u16 = crate::rebase_decision::DECISION_PROFILE;
    const MAX_CHOICES: usize = crate::rebase_decision::MAX_CHOICES;
    const MAX_PAYLOAD_BYTES: usize = crate::rebase_decision::MAX_PAYLOAD_BYTES;
    fn encoded_len(rows: &[MergeResolution]) -> Result<usize> {
        crate::rebase_decision::encoded_len(rows.len())
    }
    fn encode(plan: ContentId, rows: &[MergeResolution]) -> Result<Vec<u8>> {
        crate::rebase_decision::encode(plan, rows)
    }
    fn decode(
        bytes: &[u8],
        choices: usize,
        limit: usize,
    ) -> Result<(ContentId, Vec<MergeResolution>)> {
        let decoded = crate::rebase_decision::decode(bytes, choices, limit)?;
        Ok((decoded.plan, decoded.resolutions))
    }
    fn inspect_payload(bytes: &[u8], max_choices: usize) -> Result<(ContentId, usize)> {
        crate::rebase_decision::validate_payload(bytes, max_choices, Self::MAX_PAYLOAD_BYTES)
    }
    fn context_commitment(
        genesis: ContentId,
        context: &RebaseStepContext,
        bytes: &[u8],
    ) -> Result<ContentId> {
        crate::rebase_decision::context_commitment(genesis, context, bytes)
    }
    fn conflict(row: &MergeResolution) -> ContentId {
        row.conflict
    }
    fn validate(preview: &PreparedNativeIntegration, rows: &[MergeResolution]) -> Result<()> {
        crate::delta_merge::validate_resolutions(preview.plan(), rows)
    }
    fn decision_staging(bytes: usize, count: usize, conflicts: usize) -> Result<usize> {
        checked_add(
            checked_add(
                checked_add(bytes, 304)?,
                count
                    .checked_mul(size_of::<MergeResolution>() + 128)
                    .ok_or(Error::Limit("native rebase choice staging"))?,
            )?,
            conflicts
                .checked_mul(size_of::<ContentId>())
                .ok_or(Error::Limit("native rebase conflict staging"))?,
        )
    }
    fn validation_staging(conflicts: usize, count: usize) -> Result<usize> {
        checked_add(conflicts, count)?
            .checked_mul(size_of::<ContentId>())
            .ok_or(Error::Limit("native rebase conflict staging"))
    }
    fn candidate(
        preview: &PreparedNativeIntegration,
        session: &NativeEditSession<'_>,
        rows: &[MergeResolution],
        transaction: TransactionId,
        message: &str,
        mapped: Option<&MappedRebaseIndex>,
    ) -> Result<(RebaseIntegrationCandidate, Option<PreparedIndex>)> {
        if let Some(index) = mapped {
            preview.prepare_rebase_candidate_observed(
                session,
                rows,
                transaction,
                message,
                |changes| index.stage(changes).map(Some),
            )
        } else {
            Ok((
                preview.prepare_rebase_candidate(session, rows, transaction, message)?,
                None,
            ))
        }
    }
}

pub(crate) struct Edited;
impl Policy for Edited {
    type Resolution = RecordResolution;
    const ADAPTER_PROFILE: u16 = crate::rebase_edited::NATIVE_REBASE_ADAPTER_PROFILE;
    const DECISION_PROFILE: u16 = crate::rebase_edited_decision::DECISION_PROFILE;
    const MAX_CHOICES: usize = crate::rebase_edited_decision::MAX_CHOICES;
    const MAX_PAYLOAD_BYTES: usize = crate::rebase_edited_decision::MAX_PAYLOAD_BYTES;
    fn encoded_len(rows: &[RecordResolution]) -> Result<usize> {
        crate::rebase_edited_decision::encoded_len(rows)
    }
    fn encode(plan: ContentId, rows: &[RecordResolution]) -> Result<Vec<u8>> {
        crate::rebase_edited_decision::encode(plan, rows)
    }
    fn decode(
        bytes: &[u8],
        choices: usize,
        limit: usize,
    ) -> Result<(ContentId, Vec<RecordResolution>)> {
        let decoded = crate::rebase_edited_decision::decode(bytes, choices, limit)?;
        Ok((decoded.plan, decoded.resolutions))
    }
    fn inspect_payload(bytes: &[u8], max_choices: usize) -> Result<(ContentId, usize)> {
        crate::rebase_edited_decision::validate_payload(bytes, max_choices, Self::MAX_PAYLOAD_BYTES)
    }
    fn context_commitment(
        genesis: ContentId,
        context: &RebaseStepContext,
        bytes: &[u8],
    ) -> Result<ContentId> {
        crate::rebase_edited_decision::context_commitment(genesis, context, bytes)
    }
    fn conflict(row: &RecordResolution) -> ContentId {
        row.conflict
    }
    fn validate(preview: &PreparedNativeIntegration, rows: &[RecordResolution]) -> Result<()> {
        preview.validate_record_resolutions(rows)
    }
    fn decision_staging(bytes: usize, count: usize, conflicts: usize) -> Result<usize> {
        checked_add(
            checked_add(
                checked_add(
                    bytes
                        .checked_mul(2)
                        .ok_or(Error::Limit("native rebase decision staging"))?,
                    304,
                )?,
                count
                    .checked_mul(size_of::<RecordResolution>() + 128)
                    .ok_or(Error::Limit("native rebase choice staging"))?,
            )?,
            conflicts
                .checked_mul(size_of::<ContentId>() * 2)
                .ok_or(Error::Limit("native rebase conflict staging"))?,
        )
    }
    fn validation_staging(conflicts: usize, count: usize) -> Result<usize> {
        checked_add(
            conflicts
                .checked_mul(size_of::<ContentId>() * 2)
                .ok_or(Error::Limit("native rebase conflict staging"))?,
            count
                .checked_mul(size_of::<ContentId>())
                .ok_or(Error::Limit("native rebase conflict staging"))?,
        )
    }
    fn candidate(
        preview: &PreparedNativeIntegration,
        session: &NativeEditSession<'_>,
        rows: &[RecordResolution],
        transaction: TransactionId,
        message: &str,
        mapped: Option<&MappedRebaseIndex>,
    ) -> Result<(RebaseIntegrationCandidate, Option<PreparedIndex>)> {
        if let Some(index) = mapped {
            preview.prepare_edited_rebase_candidate_observed(
                session,
                rows,
                transaction,
                message,
                |changes| index.stage(changes).map(Some),
            )
        } else {
            Ok((
                preview.prepare_edited_rebase_candidate(session, rows, transaction, message)?,
                None,
            ))
        }
    }
}
