// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact whole-record selections, privately bound to one checked merge plan.
use super::*;
use crate::adapter::native::{check_captured_lengths, check_scope};
use crate::adapter::{RecordChangeRef, RecordRef};
use crate::{Change, MergeCommitRequest, ProjectId, TransactionId};

/// Rust input/diagnostics only, not a persisted workflow or decision encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordMergeContext {
    pub project: ProjectId,
    pub declaration: ContentId,
    pub base: ContentId,
    pub ours: ContentId,
    pub theirs: ContentId,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordMergeResolutionChoice {
    Choose(merge::Choice),
    /// Explicit complete replacement bytes. This does not invoke a field
    /// proposal, infer identity, or grant model-validation evidence.
    Edited(Vec<u8>),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordMergeResolution {
    pub address: RecordAddress,
    pub choice: RecordMergeResolutionChoice,
}
#[derive(Clone, Copy)]
pub(crate) struct RecordMergeResolutionRef<'a> {
    pub(crate) address: RecordAddressRef<'a>,
    pub(crate) selection: crate::workflow::Selection<'a>,
}

impl<'a> From<&'a RecordMergeResolution> for RecordMergeResolutionRef<'a> {
    fn from(resolution: &'a RecordMergeResolution) -> Self {
        use crate::workflow::Selection;
        Self {
            address: resolution.address.as_ref(),
            selection: match &resolution.choice {
                RecordMergeResolutionChoice::Choose(choice) => Selection::Choose(*choice),
                RecordMergeResolutionChoice::Edited(value) => Selection::Edited(value),
            },
        }
    }
}

pub struct RecordMergeRequest<'a> {
    pub context: RecordMergeContext,
    pub transaction: TransactionId,
    pub message: &'a str,
    pub resolutions: &'a [RecordMergeResolution],
}
#[derive(Clone, Copy, Debug)]
pub struct RecordMergeCandidateLimits {
    pub max_changes: usize,
    /// Conservative retained buffers/metadata; independent of operation
    /// staging and the shared lifetime pool. Not an allocator/RSS ceiling.
    pub max_retained_bytes: usize,
}
impl Default for RecordMergeCandidateLimits {
    fn default() -> Self {
        Self {
            max_changes: 10_000,
            max_retained_bytes: 16 << 20,
        }
    }
}
/// Exact model request and totals, without a writer or public constructor.
/// It can outlive its plan/owner, while its non-cloneable lease remains live.
/// No conversion to an ordinary prepared batch can drop the merge context.
pub struct PreparedRecordMergeCandidate {
    association: SessionAssociation,
    _lease: SessionLease,
    pub(super) request: CommitRequest,
    addresses: Vec<RecordAddress>,
    context: RecordMergeContext,
    next: SnapshotSummary,
    retained_bytes: usize,
}
pub(super) struct MergeCandidateParts {
    pub(super) association: SessionAssociation,
    _lease: SessionLease,
    pub(super) request: MergeCommitRequest,
    pub(super) context: RecordMergeContext,
    pub(super) next: SnapshotSummary,
}
impl PreparedRecordMergeCandidate {
    // Only an admitted pair preparation supplies this already allocated parent
    // vector. All model buffers and their original lease move without copying.
    pub(super) fn into_merge_parts(self, additional: Vec<ContentId>) -> MergeCandidateParts {
        let Self {
            association,
            _lease,
            request,
            context,
            next,
            ..
        } = self;
        MergeCandidateParts {
            association,
            _lease,
            context,
            next,
            request: MergeCommitRequest {
                branch: request.branch,
                transaction: request.transaction,
                expected_head: context.ours,
                additional_parents: additional,
                changes: request.changes,
                message: request.message,
            },
        }
    }
    pub fn context(&self) -> RecordMergeContext {
        self.context
    }
    pub(crate) fn workflow_model_request(&self) -> &CommitRequest {
        &self.request
    }

    pub fn resulting_summary(&self) -> SnapshotSummary {
        self.next
    }
    pub fn changes(&self) -> usize {
        self.request.changes.len()
    }
    pub fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }
    pub fn semantically_validated(&self) -> bool {
        false
    }
}
struct Loaded {
    bytes: Vec<u8>,
    raw_len: usize,
}
#[derive(Clone, Copy)]
enum Selection<'a> {
    Existing(Option<ContentId>),
    Edited(&'a [u8]),
}
fn load(
    snapshot: &NativeRecordSnapshot<'_>,
    id: ElementId,
    address: RecordAddressRef<'_>,
    expected: Option<ContentId>,
    cx: &mut OperationContext<'_>,
) -> Result<Option<Loaded>> {
    let bytes = snapshot.value(id, cx)?;
    let checked = (|| match bytes.as_deref() {
        Some(bytes) => {
            cx.charge_work(add(bytes.len(), 4)?)?;
            if Some(crate::draft::blob_id(bytes)) != expected {
                return Err(Error::Integrity(
                    "record merge source commitment changed".into(),
                ));
            }
            let record = codec::decode_record(id, bytes, cx)?;
            cx.charge_work(add(address.namespace.len(), address.key.len())?)?;
            if record.address != address {
                return Err(Error::Integrity(
                    "record merge source address changed".into(),
                ));
            }
            check_captured_lengths(snapshot.limits, record.address, record.value.len())?;
            Ok(Some(record.value.len()))
        }
        None if expected.is_some() => {
            Err(Error::Integrity("record merge source disappeared".into()))
        }
        None => Ok(None),
    })();
    match checked {
        Ok(raw) => Ok(bytes
            .zip(raw)
            .map(|(bytes, raw_len)| Loaded { bytes, raw_len })),
        Err(error) => {
            if let Some(bytes) = bytes {
                cx.release_staging(bytes.len())?;
            }
            Err(error)
        }
    }
}
fn payload_bytes(value: &Option<Loaded>) -> usize {
    value.as_ref().map_or(0, |v| v.bytes.len())
}
impl RecordMergePlan<'_, '_> {
    pub fn context(&self) -> RecordMergeContext {
        RecordMergeContext {
            project: self.session.declaration().project,
            declaration: self.declaration_id(),
            base: self.base(),
            ours: self.ours(),
            theirs: self.theirs(),
        }
    }
    /// Resolve every conflict exactly once; choices on automatic rows refuse.
    /// Unchanged results remain explicit empty candidates. Integration versus
    /// rebase publication/Skip policy belongs to the guarded workflow driver.
    pub fn prepare_candidate(
        &self,
        request: &RecordMergeRequest<'_>,
        limits: RecordMergeCandidateLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<PreparedRecordMergeCandidate> {
        self.prepare_borrowed_candidate(
            request.context,
            request.transaction,
            request.message,
            request
                .resolutions
                .iter()
                .map(RecordMergeResolutionRef::from),
            limits,
            cx,
        )
    }

    pub(crate) fn prepare_borrowed_candidate<'a>(
        &self,
        context: RecordMergeContext,
        transaction: TransactionId,
        message: &str,
        resolutions: impl ExactSizeIterator<Item = RecordMergeResolutionRef<'a>> + Clone,
        limits: RecordMergeCandidateLimits,
        cx: &mut OperationContext<'_>,
    ) -> Result<PreparedRecordMergeCandidate> {
        self.session
            .check_merge_endpoints(self.base, self.theirs, cx)?;
        cx.charge_work(5 * 32)?;
        if context != self.context() {
            return Err(Error::Invalid(
                "record merge request context mismatch".into(),
            ));
        }
        let core = self.session.current.core_limits;
        if core.max_message_bytes > 4096 {
            return Err(Error::Invalid(
                "message limit exceeds profile maximum".into(),
            ));
        }
        if message.len() > core.max_message_bytes {
            return Err(Error::Limit("record merge message bytes"));
        }
        if resolutions.len() != self.summary.conflicts {
            return Err(Error::Invalid("record merge conflict choice count".into()));
        }
        let capacity = self
            .rows
            .len()
            .min(limits.max_changes)
            .min(core.max_changes);
        let metadata = capacity
            .checked_mul(size_of::<Change>() + size_of::<RecordAddress>())
            .ok_or(Error::Limit("record merge candidate metadata"))?;
        let initial = add(
            size_of::<PreparedRecordMergeCandidate>(),
            add(
                metadata,
                add(self.session.owner.branch().len(), message.len())?,
            )?,
        )?;
        if initial > limits.max_retained_bytes {
            return Err(Error::Limit("record merge candidate bytes"));
        }
        // Complete borrowed input admission before copying edited payloads or
        // retaining result frames. No canonical decision codec is invented.
        cx.charge_input(message.len())?;
        cx.charge_work(add(message.len(), self.session.owner.branch().len())?)?;
        for resolution in resolutions.clone() {
            cx.check_address(resolution.address)?;
            check_captured_lengths(self.session.current.limits, resolution.address, 0)?;
            let mut input = add(
                resolution.address.namespace.len(),
                resolution.address.key.len(),
            )?;
            if let crate::workflow::Selection::Edited(value) = resolution.selection {
                check_captured_lengths(
                    self.session.current.limits,
                    resolution.address,
                    value.len(),
                )?;
                cx.check_record_lengths(
                    resolution.address.namespace.len(),
                    resolution.address.key.len(),
                    value.len(),
                )?;
                let encoded = envelope_len(
                    resolution.address.namespace.len(),
                    resolution.address.key.len(),
                    value.len(),
                )?;
                if encoded > core.max_value_bytes
                    || encoded > core.max_commit_bytes
                    || encoded > limits.max_retained_bytes
                {
                    return Err(Error::Limit("record merge edited payload bytes"));
                }
                input = add(input, value.len())?;
            }
            cx.charge_input(input)?;
            cx.charge_work(add(input, 1)?)?;
        }
        let mut lease = self.session.owner.reserve(initial)?;
        let mut owned = 0;
        let mut retained = initial;
        let mut payload = 0;
        let mut next = self.session.summary();
        let mut changes = Vec::new();
        let mut addresses = Vec::new();
        let result = (|| {
            cx.reserve_staging(initial)?;
            owned = initial;
            // Keep the existing conservative per-entry allowance. The
            // borrowed selection fits within the included entry overhead.
            let map_bytes = resolutions
                .len()
                .checked_mul(size_of::<(ElementId, &RecordMergeResolution)>() + 128)
                .ok_or(Error::Limit("record merge choice metadata"))?;
            cx.reserve_staging(map_bytes)?;
            owned = add(owned, map_bytes)?;
            let mut choices = BTreeMap::new();
            for resolution in resolutions {
                let id = codec::record_id(resolution.address, cx)?;
                cx.charge_work(
                    128 * ((usize::BITS - self.rows.len().max(choices.len()).leading_zeros())
                        as usize
                        + 1),
                )?;
                let row = self
                    .rows
                    .get(&id)
                    .ok_or_else(|| Error::Invalid("record merge choice outside plan".into()))?;
                cx.charge_work(add(row.address.namespace.len(), row.address.key.len())?)?;
                if row.address.as_ref() != resolution.address
                    || !matches!(row.as_ref().decision, merge::Decision::Conflict(_))
                    || choices.insert(id, resolution.selection).is_some()
                {
                    return Err(Error::Invalid(
                        "duplicate or automatic record merge choice".into(),
                    ));
                }
            }
            changes
                .try_reserve_exact(capacity)
                .map_err(|_| Error::Limit("record merge change allocation"))?;
            addresses
                .try_reserve_exact(capacity)
                .map_err(|_| Error::Limit("record merge address allocation"))?;
            for (id, row) in &self.rows {
                cx.charge_work(
                    128 * ((usize::BITS - self.rows.len().leading_zeros()) as usize + 1),
                )?;
                let choice = choices.get(id).copied();
                let selected = match choice {
                    Some(crate::workflow::Selection::Edited(raw)) => Selection::Edited(raw),
                    _ => Selection::Existing(
                        merge::select(
                            row.versions[0],
                            row.versions[1],
                            row.versions[2],
                            choice.map(|choice| match choice {
                                crate::workflow::Selection::Choose(choice) => choice,
                                _ => unreachable!("edited selection handled separately"),
                            }),
                        )
                        .map_err(|_| Error::Invalid("incomplete record merge selection".into()))?,
                    ),
                };
                if matches!(selected, Selection::Existing(value) if value == row.versions[1]) {
                    continue;
                }
                let mut temporary = 0;
                let row_result = (|| {
                    let old = load(
                        &self.session.current,
                        *id,
                        row.address.as_ref(),
                        row.versions[1],
                        cx,
                    )?;
                    temporary = payload_bytes(&old);
                    let new = match selected {
                        Selection::Existing(Some(selected)) => {
                            let source = if row.versions[0] == Some(selected) {
                                self.base
                            } else {
                                self.theirs
                            };
                            load(source, *id, row.address.as_ref(), Some(selected), cx)?
                        }
                        Selection::Existing(None) => None,
                        Selection::Edited(raw) => {
                            let bytes = codec::encode_record(
                                RecordRef {
                                    address: row.address.as_ref(),
                                    value: raw,
                                },
                                cx,
                            )?;
                            cx.reserve_staging(bytes.len())?;
                            Some(Loaded {
                                bytes,
                                raw_len: raw.len(),
                            })
                        }
                    };
                    temporary = add(temporary, payload_bytes(&new))?;
                    if payload_bytes(&new) > core.max_value_bytes {
                        return Err(Error::Limit("record merge projected value bytes"));
                    }
                    if matches!(selected, Selection::Existing(_)) {
                        cx.charge_output(payload_bytes(&new))?;
                    }
                    let new_id = if let Some(new) = &new {
                        cx.charge_work(add(new.bytes.len(), 4)?)?;
                        Some(crate::draft::blob_id(&new.bytes))
                    } else {
                        None
                    };
                    if new_id == row.versions[1] {
                        return Ok(());
                    }
                    if changes.len() >= capacity {
                        return Err(Error::Limit("record merge candidate changes"));
                    }
                    let bytes = add(
                        payload_bytes(&new),
                        add(row.address.namespace.len(), row.address.key.len())?,
                    )?;
                    let after = add(retained, bytes)?;
                    if after > limits.max_retained_bytes {
                        return Err(Error::Limit("record merge candidate bytes"));
                    }
                    payload = add(payload, payload_bytes(&new))?;
                    if payload > core.max_commit_bytes {
                        return Err(Error::Limit("record merge candidate payload bytes"));
                    }
                    lease.grow(bytes)?;
                    let address_bytes = add(row.address.namespace.len(), row.address.key.len())?;
                    cx.charge_output(address_bytes)?;
                    cx.reserve_staging(address_bytes)?;
                    owned = add(owned, address_bytes)?;
                    cx.charge_work(address_bytes)?;
                    let address = RecordAddress {
                        namespace: copy(&row.address.namespace)?,
                        key: copy(&row.address.key)?,
                    };
                    if let Some(old) = &old {
                        next.records = next.records.checked_sub(1).ok_or_else(|| {
                            Error::Integrity("record merge count underflow".into())
                        })?;
                        next.record_bytes = next
                            .record_bytes
                            .checked_sub(add(address_bytes, old.raw_len)?)
                            .ok_or_else(|| {
                                Error::Integrity("record merge byte underflow".into())
                            })?;
                    }
                    if let Some(new) = &new {
                        next.records = add(next.records, 1)?;
                        next.record_bytes =
                            add(next.record_bytes, add(address_bytes, new.raw_len)?)?;
                    }
                    // Transfer exactly the new payload's staging reservation
                    // into retained ownership; old read scratch is released.
                    let new_len = payload_bytes(&new);
                    temporary -= new_len;
                    owned = add(owned, new_len)?;
                    changes.push(Change {
                        element: *id,
                        expected: row.versions[1],
                        value: new.map(|v| v.bytes),
                    });
                    addresses.push(address);
                    retained = after;
                    Ok(())
                })();
                let released = cx.release_staging(temporary);
                row_result?;
                released?;
            }
            if next.records > self.session.current.limits.max_records
                || next.record_bytes > self.session.current.limits.max_record_bytes
            {
                return Err(Error::Limit("record merge resulting model bounds"));
            }
            cx.charge_output(add(self.session.owner.branch().len(), message.len())?)?;
            let branch = String::from_utf8(copy(self.session.owner.branch().as_bytes())?)
                .expect("copied branch UTF-8");
            let message =
                String::from_utf8(copy(message.as_bytes())?).expect("copied message UTF-8");
            self.session
                .check_merge_endpoints(self.base, self.theirs, cx)?;
            Ok(CommitRequest {
                branch,
                transaction,
                expected_head: Some(self.ours()),
                changes,
                message,
            })
        })();
        let released = cx.release_staging(owned);
        if matches!(
            &result,
            Err(Error::Io(_)
                | Error::Storage(_)
                | Error::StorageQuarantined(_)
                | Error::StorageUncertain(_)
                | Error::Integrity(_)
                | Error::Missing(_))
        ) {
            self.session.owner.retire();
        }
        let request = result?;
        released?;
        Ok(PreparedRecordMergeCandidate {
            association: self.session.owner.association(),
            _lease: lease,
            request,
            addresses,
            context: self.context(),
            next,
            retained_bytes: retained,
        })
    }
}
impl RecordEditSession<'_> {
    pub(super) fn check_merge_candidate(
        &self,
        candidate: &PreparedRecordMergeCandidate,
    ) -> Result<()> {
        self.owner.ready()?;
        if !self.owner.matches(&candidate.association) {
            return Err(Error::Invalid(
                "record merge candidate owner mismatch".into(),
            ));
        }
        Ok(())
    }
    /// Inspect a retained candidate from this actual owner, without checking
    /// branch freshness or granting permission to publish it. Bytes borrow one
    /// callback. No writer or cursor adoption is performed by this method.
    pub fn visit_merge_candidate(
        &self,
        candidate: &PreparedRecordMergeCandidate,
        cx: &mut OperationContext<'_>,
        mut visitor: impl FnMut(RecordChangeRef<'_>, &mut OperationContext<'_>) -> Result<()>,
    ) -> Result<()> {
        cx.check()?;
        self.check_merge_candidate(candidate)?;
        let scope = cx.scope();
        for (change, address) in candidate.request.changes.iter().zip(&candidate.addresses) {
            cx.check_address(address.as_ref())?;
            cx.charge_work(add(1, add(address.namespace.len(), address.key.len())?)?)?;
            let value = change
                .value
                .as_deref()
                .map(|bytes| codec::decode_record(change.element, bytes, cx))
                .transpose()?;
            if value.is_none() {
                cx.charge_record(address.namespace.len(), address.key.len(), 0)?;
            }
            if value.is_some_and(|v| v.address != address.as_ref()) {
                return Err(Error::Integrity(
                    "record merge candidate address mismatch".into(),
                ));
            }
            visitor(
                RecordChangeRef {
                    address: address.as_ref(),
                    expected_blob: change.expected,
                    value: value.map(|v| v.value),
                },
                cx,
            )?;
            check_scope(cx, &scope)?;
        }
        check_scope(cx, &scope)?;
        self.owner.ready()?;
        cx.check()
    }
}
