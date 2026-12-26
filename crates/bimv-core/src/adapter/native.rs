// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native storage of generic adapter records. No format interpretation occurs.
//!
//! Opening verifies a complete model once. Point reads and batch preparation
//! then inspect only selected records; they do not certify application semantics.
//! Returned ordinary core requests still require the guarded native writer.
use super::{
    AdapterDeclaration, AdapterDescriptor, ByteSource, DecompositionReport, FileAdapter,
    IdentityKind, OperationContext, OperationLimits, OperationScope, ReconstructionKind,
    ReconstructionReport, RecordAddressRef, RecordBatch, RecordRef, RecordSink, RecordSource,
    codec,
};
use crate::{
    Change, CommitRequest, ContentId, ElementId, Error, Limits, LocalDraftCapabilities, Receipt,
    RecordReadLimits, Repository, Result, TransactionId, draft_replay::RevisionValuePair,
};
use serde::Serialize;
use std::{collections::BTreeMap, mem::size_of};

mod changes;
mod multi;
mod session;
mod staged;
pub(crate) use session::RecordMergeResolutionRef;
pub use session::{
    PreparedRecordBatch, PreparedRecordMergeCandidate, PreparedRecordMergePair, PreparedRecordPair,
    RecordBatchReceipt, RecordEditSession, RecordMergeCandidateLimits, RecordMergeContext,
    RecordMergeLimits, RecordMergePairReceipt, RecordMergePlan, RecordMergeRequest,
    RecordMergeResolution, RecordMergeResolutionChoice, RecordMergeRowRef, RecordMergeSummary,
    RecordPairReceipt,
};
pub use staged::{ReplacementBase, StagedRecordSave};

fn invalid(message: &'static str) -> Error {
    Error::Invalid(message.into())
}
fn check_scope(cx: &OperationContext<'_>, expected: &OperationScope) -> Result<()> {
    if !cx.same_scope(expected) {
        return Err(invalid("adapter native callback replaced its context"));
    }
    cx.check()
}
fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).ok_or(Error::Limit("adapter native bytes"))
}
pub(crate) fn envelope_len(namespace: usize, key: usize, value: usize) -> Result<usize> {
    add(30, add(namespace, add(key, value)?)?)
}
fn record_envelope_cap(limits: OperationLimits) -> Result<usize> {
    envelope_len(
        limits.max_namespace_bytes,
        limits.max_key_bytes,
        limits.max_value_bytes,
    )
}
fn envelope_cap(cx: &OperationContext<'_>) -> Result<usize> {
    let limits = cx.limits();
    Ok(record_envelope_cap(limits)?
        .max(limits.max_metadata_bytes)
        .min(cx.remaining_input_bytes()))
}

fn read_point(
    maximum_bytes: usize,
    cx: &mut OperationContext<'_>,
    read: impl FnOnce(usize) -> Result<Option<Vec<u8>>>,
) -> Result<Option<Vec<u8>>> {
    charge_point_work(cx)?;
    read_value_payload(maximum_bytes, cx, read)
}

fn read_value_payload(
    maximum_bytes: usize,
    cx: &mut OperationContext<'_>,
    read: impl FnOnce(usize) -> Result<Option<Vec<u8>>>,
) -> Result<Option<Vec<u8>>> {
    // Check bounds before hashing or copying the stored value.
    let read_cap = maximum_bytes
        .min(envelope_cap(cx)?)
        .min((cx.limits().max_work - cx.work().work).saturating_sub(4) / 2);
    let staging_cap = cx.remaining_staging_bytes();
    let value = match read(read_cap.min(staging_cap)) {
        Err(Error::Limit("bounded value bytes")) if staging_cap < read_cap => {
            return Err(Error::Limit("staging bytes"));
        }
        result => result?,
    };
    if let Some(bytes) = &value {
        cx.charge_work(add(bytes.len(), 4)?)?;
        cx.reserve_staging(bytes.len())?;
    }
    Ok(value)
}

fn charge_point_work(cx: &mut OperationContext<'_>) -> Result<()> {
    cx.charge_work(
        (crate::tree::MAX_DEPTH + 2) * crate::tree::MAX_NODE_BYTES
            + crate::revision::MAX_MERGE_REVISION_BYTES,
    )
}

/// Inspect the declaration at an exact revision without opening the model.
/// The declaration records the host's claims. It does not certify identity,
/// adapter availability, semantic compatibility, or other model records.
pub fn read_revision_declaration(
    repository: &Repository,
    revision: ContentId,
    cx: &mut OperationContext<'_>,
) -> Result<Option<(ContentId, AdapterDeclaration)>> {
    read_declaration(repository.project(), cx, |limit| {
        repository.value_bounded(revision, codec::manifest_id(), limit)
    })
}

fn read_declaration(
    project: crate::ProjectId,
    cx: &mut OperationContext<'_>,
    read: impl FnOnce(usize) -> Result<Option<Vec<u8>>>,
) -> Result<Option<(ContentId, AdapterDeclaration)>> {
    let manifest = read_point(cx.remaining_metadata_bytes(), cx, read)?;
    let Some(bytes) = manifest else {
        return Ok(None);
    };
    let result = decode_revision_declaration(project, &bytes, cx);
    cx.release_staging(bytes.len())?;
    result.map(Some)
}

/// Maximum number of projected IDs in one selected comparison.
pub const MAX_RECORD_SELECTION: usize = 256;

/// Immutable commitments for one changed record. A null side means absence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SelectedRecordChange {
    pub element: ElementId,
    pub before: Option<ContentId>,
    pub after: Option<ContentId>,
}

/// Check declared comparability for two exact revisions before a full diff.
pub fn check_record_comparison_declarations(
    repository: &Repository,
    before: ContentId,
    after: ContentId,
    expected: ContentId,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    let tx = repository.db.begin_read()?;
    comparison_endpoints(repository, &tx, [before, after], expected, 1, cx)?;
    Ok(())
}

/// Compare only the selected projected IDs, in request order, in one read.
/// This verifies declarations, revision envelopes and queried tree paths.
/// Payloads are left unread, and object identity is still host-defined.
pub fn compare_record_selection(
    repository: &Repository,
    before: ContentId,
    after: ContentId,
    expected: ContentId,
    elements: &[ElementId],
    cx: &mut OperationContext<'_>,
) -> Result<Vec<SelectedRecordChange>> {
    if !(1..=MAX_RECORD_SELECTION).contains(&elements.len()) {
        return Err(Error::Limit("record comparison selection rows"));
    }
    if elements.contains(&codec::manifest_id()) {
        return Err(invalid(
            "record comparison selection contains the adapter declaration",
        ));
    }
    let tx = repository.db.begin_read()?;
    let mut values = comparison_endpoints(
        repository,
        &tx,
        [before, after],
        expected,
        elements.len() + 1,
        cx,
    )?;
    let mut rows = Vec::with_capacity(elements.len());
    for &element in elements {
        charge_point_work(cx)?;
        let before = values.blob(false, element)?;
        charge_point_work(cx)?;
        let after = values.blob(true, element)?;
        if before != after {
            rows.push(SelectedRecordChange {
                element,
                before,
                after,
            });
        }
    }
    cx.check()?;
    Ok(rows)
}

fn comparison_endpoints(
    repository: &Repository,
    tx: &redb::ReadTransaction,
    revisions: [ContentId; 2],
    expected: ContentId,
    points: usize,
    cx: &mut OperationContext<'_>,
) -> Result<RevisionValuePair> {
    let mut values = repository.revision_value_pair_at(tx, revisions, points)?;
    for after in [false, true] {
        let (actual, declaration) = read_declaration(repository.project(), cx, |cap| {
            values.value(after, codec::manifest_id(), cap)
        })?
        .ok_or_else(|| invalid("comparison endpoint has no adapter declaration"))?;
        if actual != expected {
            return Err(invalid("comparison adapter declaration does not match"));
        }
        if declaration.descriptor.identity == IdentityKind::RepresentationOnly
            || declaration.descriptor.reconstruction != ReconstructionKind::ExactRecords
        {
            return Err(invalid(
                "comparison requires an identity-bearing structured adapter",
            ));
        }
    }
    Ok(values)
}

fn decode_revision_declaration(
    project: crate::ProjectId,
    bytes: &[u8],
    cx: &mut OperationContext<'_>,
) -> Result<(ContentId, AdapterDeclaration)> {
    let declaration = codec::decode_declaration(bytes, cx).map_err(|error| match error {
        Error::Invalid(ref detail)
            if matches!(
                detail.as_str(),
                super::context::CANCELLED | super::context::CLOCK_MOVED_BACKWARDS
            ) =>
        {
            error
        }
        Error::Invalid(detail) => Error::Integrity(format!("stored adapter declaration: {detail}")),
        error => error,
    })?;
    if declaration.project != project {
        return Err(Error::Integrity(
            "stored adapter declaration belongs to another project".into(),
        ));
    }
    cx.charge_work(bytes.len())?;
    Ok((ContentId::hash(bytes), declaration))
}
fn check_captured_lengths(
    limits: OperationLimits,
    address: RecordAddressRef<'_>,
    value: usize,
) -> Result<()> {
    if address.namespace.len() > limits.max_namespace_bytes {
        return Err(Error::Limit("captured adapter namespace bytes"));
    }
    if address.key.len() > limits.max_key_bytes {
        return Err(Error::Limit("captured adapter key bytes"));
    }
    if value > limits.max_value_bytes {
        return Err(Error::Limit("captured adapter value bytes"));
    }
    Ok(())
}
fn read_limits(cx: &OperationContext<'_>) -> Result<RecordReadLimits> {
    Ok(RecordReadLimits {
        max_records: add(cx.remaining_records(), 1)?,
        max_value_bytes: envelope_cap(cx)?,
        max_total_bytes: cx.remaining_input_bytes(),
    })
}

fn visit_with_context(
    repository: &Repository,
    revision: ContentId,
    cx: &mut OperationContext<'_>,
    mut visitor: impl FnMut(crate::ElementId, ContentId, &[u8], &mut OperationContext<'_>) -> Result<()>,
) -> Result<()> {
    use crate::record_read::RecordReadEvent;
    repository.visit_records_preflight_with_blob(revision, read_limits(cx)?, |event, blob| {
        match event {
            RecordReadEvent::BeforeStructureHash { max_encoded_bytes } => {
                cx.charge_work(add(max_encoded_bytes, 1)?)
            }
            RecordReadEvent::BeforeHash { value_bytes, .. } => {
                if value_bytes > cx.remaining_input_bytes() {
                    return Err(Error::Limit("adapter input bytes"));
                }
                cx.charge_work(add(value_bytes, 4)?)
            }
            RecordReadEvent::Verified { element, value } => visitor(
                element,
                blob.expect("verified value has a blob ID"),
                value,
                cx,
            ),
        }
    })?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapshotSummary {
    pub records: usize,
    /// Complete namespace, key and raw value bytes, excluding core framing.
    pub record_bytes: usize,
}
impl SnapshotSummary {
    fn observe(&mut self, record: RecordRef<'_>) -> Result<()> {
        self.records = add(self.records, 1)?;
        self.record_bytes = add(self.record_bytes, record_bytes(record)?)?;
        Ok(())
    }
}
fn record_bytes(record: RecordRef<'_>) -> Result<usize> {
    add(
        record.address.namespace.len(),
        add(record.address.key.len(), record.value.len())?,
    )
}

/// Privately captured complete generic-record baseline, not a semantic proof.
/// Historical revisions are allowed; this does not establish branch freshness.
pub struct NativeRecordSnapshot<'repo> {
    repository: &'repo Repository,
    revision: ContentId,
    declaration: AdapterDeclaration,
    declaration_id: ContentId,
    capabilities: LocalDraftCapabilities,
    summary: SnapshotSummary,
    limits: OperationLimits,
    core_limits: Limits,
}
impl<'repo> NativeRecordSnapshot<'repo> {
    pub fn open(
        repository: &'repo Repository,
        revision: ContentId,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        Self::open_with_progress(repository, revision, cx, |_| {})
    }

    /// Verify a complete historical snapshot, reporting the number of records
    /// verified so far. The final count can be reported before a caller's
    /// additional operation checks complete.
    pub fn open_with_progress(
        repository: &'repo Repository,
        revision: ContentId,
        cx: &mut OperationContext<'_>,
        mut progress: impl FnMut(usize),
    ) -> Result<Self> {
        const PROGRESS_INTERVAL: usize = 1024;
        cx.check()?;
        repository.check_storage_health()?;
        let capabilities = repository.local_draft_capabilities()?;
        let mut declaration = None;
        let mut summary = SnapshotSummary::default();
        visit_with_context(repository, revision, cx, |id, _, bytes, cx| {
            if id == codec::manifest_id() {
                if declaration.is_some() {
                    return Err(invalid("duplicate adapter declaration"));
                }
                let decoded = codec::decode_declaration(bytes, cx)?;
                if decoded.project != repository.project() {
                    return Err(invalid("adapter declaration belongs to another project"));
                }
                declaration = Some((decoded, ContentId::hash(bytes)));
            } else {
                summary.observe(codec::decode_record(id, bytes, cx)?)?;
                if summary.records.is_multiple_of(PROGRESS_INTERVAL) {
                    progress(summary.records);
                }
            }
            Ok(())
        })?;
        let (declaration, declaration_id) =
            declaration.ok_or_else(|| invalid("missing generic adapter declaration"))?;
        repository.check_local_draft_capabilities(capabilities)?;
        repository.check_storage_health()?;
        cx.check()?;
        if !summary.records.is_multiple_of(PROGRESS_INTERVAL) {
            progress(summary.records);
        }
        Ok(Self {
            repository,
            revision,
            declaration,
            declaration_id,
            capabilities,
            summary,
            limits: cx.limits(),
            core_limits: repository.draft_limits(),
        })
    }
    /// Verify two exact revisions with one shared, pinned structural scan.
    /// Both must have the same declaration. This opening grants no model
    /// identity or merge authority and accepts representation-only archives.
    pub fn open_pair(
        repository: &'repo Repository,
        before: ContentId,
        after: ContentId,
        cx: &mut OperationContext<'_>,
    ) -> Result<[Self; 2]> {
        cx.check()?;
        multi::open(
            repository,
            repository.project(),
            [before, after],
            None,
            repository.local_draft_capabilities()?,
            cx,
        )
    }

    pub fn declaration(&self) -> &AdapterDeclaration {
        &self.declaration
    }
    pub fn declaration_id(&self) -> ContentId {
        self.declaration_id
    }
    pub fn revision(&self) -> ContentId {
        self.revision
    }
    pub fn summary(&self) -> SnapshotSummary {
        self.summary
    }
    fn ready(&self, cx: &OperationContext<'_>) -> Result<()> {
        cx.check()?;
        self.repository.check_storage_health()?;
        self.repository
            .check_local_draft_capabilities(self.capabilities)
    }
    fn value(&self, id: ElementId, cx: &mut OperationContext<'_>) -> Result<Option<Vec<u8>>> {
        self.ready(cx)?;
        read_point(record_envelope_cap(self.limits)?, cx, |cap| {
            self.repository.value_bounded(self.revision, id, cap)
        })
    }

    fn visit_encoded(
        &self,
        cx: &mut OperationContext<'_>,
        visitor: impl FnMut(
            ElementId,
            ContentId,
            RecordRef<'_>,
            &[u8],
            &mut OperationContext<'_>,
        ) -> Result<()>,
    ) -> Result<()> {
        self.ready(cx)?;
        visit_declared_records(
            self.repository,
            self.revision,
            self.declaration_id,
            cx,
            visitor,
        )?;
        self.ready(cx)
    }
}

/// Deliver one exact revision to an adapter that stages its output privately.
/// The bounded declaration lookup must match the expected adapter before any
/// records are delivered. The walk verifies that declaration again and checks
/// every record and its address in one pinned native read. A callback can
/// receive records before a later verification failure, so the caller may
/// publish its output only after this function succeeds.
pub fn stream_revision_records(
    repository: &Repository,
    revision: ContentId,
    expected: &AdapterDescriptor,
    sink: &mut dyn RecordSink,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    stream_encoded_revision_records(repository, revision, expected, cx, |record, _, cx| {
        sink.record(record, cx)
    })
}

/// Visit the verified canonical record bytes without re-encoding payloads.
/// A consumer must only publish its output after the full scan succeeds.
pub fn stream_encoded_revision_records(
    repository: &Repository,
    revision: ContentId,
    expected: &AdapterDescriptor,
    cx: &mut OperationContext<'_>,
    mut visit: impl FnMut(RecordRef<'_>, &[u8], &mut OperationContext<'_>) -> Result<()>,
) -> Result<()> {
    cx.check()?;
    repository.check_storage_health()?;
    let capabilities = repository.local_draft_capabilities()?;
    let (declaration_id, declaration) = read_revision_declaration(repository, revision, cx)?
        .ok_or_else(|| invalid("missing generic adapter declaration"))?;
    if &declaration.descriptor != expected {
        return Err(invalid(
            "adapter descriptor does not match model declaration",
        ));
    }
    visit_declared_records(
        repository,
        revision,
        declaration_id,
        cx,
        |_, _, record, bytes, cx| visit(record, bytes, cx),
    )?;
    repository.check_local_draft_capabilities(capabilities)?;
    repository.check_storage_health()
}

fn visit_declared_records(
    repository: &Repository,
    revision: ContentId,
    declaration_id: ContentId,
    cx: &mut OperationContext<'_>,
    mut visitor: impl FnMut(
        ElementId,
        ContentId,
        RecordRef<'_>,
        &[u8],
        &mut OperationContext<'_>,
    ) -> Result<()>,
) -> Result<()> {
    let scope = cx.scope();
    let mut found = false;
    visit_with_context(repository, revision, cx, |id, blob, bytes, cx| {
        if id == codec::manifest_id() {
            cx.charge_input(bytes.len())?;
            cx.charge_work(bytes.len())?;
            if found || ContentId::hash(bytes) != declaration_id {
                return Err(invalid("adapter declaration changed"));
            }
            found = true;
        } else {
            visitor(id, blob, codec::decode_record(id, bytes, cx)?, bytes, cx)?;
            check_scope(cx, &scope)?;
        }
        Ok(())
    })?;
    if !found {
        return Err(invalid("missing generic adapter declaration"));
    }
    check_scope(cx, &scope)
}

impl RecordSource for NativeRecordSnapshot<'_> {
    fn visit(&self, out: &mut dyn RecordSink, cx: &mut OperationContext<'_>) -> Result<()> {
        self.visit_encoded(cx, |_, _, record, _, cx| out.record(record, cx))
    }

    fn read(
        &self,
        address: RecordAddressRef<'_>,
        out: &mut dyn RecordSink,
        cx: &mut OperationContext<'_>,
    ) -> Result<bool> {
        let scope = cx.scope();
        let id = codec::record_id(address, cx)?;
        let Some(bytes) = self.value(id, cx)? else {
            self.ready(cx)?;
            return Ok(false);
        };
        let result = (|| {
            let record = codec::decode_record(id, &bytes, cx)?;
            if record.address != address {
                return Err(invalid("adapter projected address collision"));
            }
            out.record(record, cx)?;
            check_scope(cx, &scope)?;
            self.ready(cx)
        })();
        let released = if cx.same_scope(&scope) {
            cx.release_staging(bytes.len())
        } else {
            Err(invalid("adapter native callback replaced its context"))
        };
        result?;
        released?;
        Ok(true)
    }
}

/// Recompose one checked native snapshot through its declared format adapter.
/// The caller's sink may have received partial bytes on any error and must be
/// discarded unless this function succeeds. File-level atomic publication is
/// the responsibility of the caller's filesystem/host layer.
pub fn export_file_model(
    snapshot: &NativeRecordSnapshot<'_>,
    adapter: &dyn FileAdapter,
    output: &mut dyn super::ByteSink,
    cx: &mut OperationContext<'_>,
) -> Result<ReconstructionReport> {
    let scope = cx.scope();
    snapshot.ready(cx)?;
    if adapter.descriptor() != &snapshot.declaration.descriptor {
        return Err(invalid(
            "adapter descriptor does not match model declaration",
        ));
    }
    let report = adapter.recompose(snapshot, output, cx)?;
    check_scope(cx, &scope)?;
    snapshot.ready(cx)?;
    if report.records != snapshot.summary.records {
        return Err(invalid("adapter reconstruction record count mismatch"));
    }
    Ok(report)
}

pub struct ImportModel<'a> {
    pub branch: &'a str,
    pub transaction: TransactionId,
    pub declaration: &'a AdapterDeclaration,
    pub message: &'a str,
}
struct ImportSink {
    scope: OperationScope,
    limits: Limits,
    bytes: usize,
    changes: BTreeMap<ElementId, Change>,
    failed: bool,
}
impl RecordSink for ImportSink {
    fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        if self.failed {
            return Err(invalid("adapter import collector already refused"));
        }
        let result = self.collect(record, cx);
        self.failed |= result.is_err();
        result
    }
}
impl ImportSink {
    fn collect(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        if !cx.same_scope(&self.scope) {
            return Err(invalid("adapter callback reset its context"));
        }
        let id = codec::record_id(record.address, cx)?;
        if self.changes.contains_key(&id) {
            return Err(invalid("duplicate or colliding adapter address"));
        }
        if self.changes.len() >= self.limits.max_changes {
            return Err(Error::Limit("adapter import changes"));
        }
        let len = envelope_len(
            record.address.namespace.len(),
            record.address.key.len(),
            record.value.len(),
        )?;
        if len > self.limits.max_value_bytes {
            return Err(Error::Limit("adapter projected value bytes"));
        }
        self.bytes = add(self.bytes, len)?;
        if self.bytes > self.limits.max_commit_bytes {
            return Err(Error::Limit("adapter projected commit bytes"));
        }
        // Includes retained envelope and conservative logical map metadata.
        // This is not an allocator/native-cache/RSS reservation.
        cx.reserve_staging(add(len, size_of::<Change>() + size_of::<ElementId>() + 64)?)?;
        let value = codec::encode_record(record, cx)?;
        self.changes.insert(
            id,
            Change {
                element: id,
                expected: None,
                value: Some(value),
            },
        );
        Ok(())
    }
}

/// Decompose a file with a format adapter and publish its complete record
/// projection as one initial model revision. The adapter descriptor must match
/// the declaration that will be committed with that revision. This operation
/// preserves structured records; it does not promise original container bytes
/// or semantic validity. Opaque adapters may provide exact-file reconstruction.
pub struct FileImportOptions<'a> {
    pub scratch_directory: &'a std::path::Path,
    /// Maximum bytes retained in the private payload spool on disk.
    pub max_spool_bytes: usize,
    pub max_records: usize,
}

pub fn import_file_model(
    repository: &Repository,
    adapter: &dyn FileAdapter,
    input: &mut dyn ByteSource,
    options: FileImportOptions<'_>,
    request: &ImportModel<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<(Receipt, DecompositionReport)> {
    let scope = cx.scope();
    let initial_staging = cx.work().staging_bytes;
    let result = import_file_model_inner(repository, adapter, input, options, request, cx);
    if cx.same_scope(&scope)
        && let Some(reserved) = cx.work().staging_bytes.checked_sub(initial_staging)
    {
        // This cleanup must not turn a successful durable commit into an
        // apparent failure; the owned import staging is already dropped.
        let _ = cx.release_staging(reserved);
    }
    match result {
        Ok(value) => Ok(value),
        Err(_) if !cx.same_scope(&scope) => Err(invalid("file import operation context changed")),
        Err(error) => Err(error),
    }
}

fn import_file_model_inner(
    repository: &Repository,
    adapter: &dyn FileAdapter,
    input: &mut dyn ByteSource,
    options: FileImportOptions<'_>,
    request: &ImportModel<'_>,
    cx: &mut OperationContext<'_>,
) -> Result<(Receipt, DecompositionReport)> {
    cx.check()?;
    repository.check_storage_health()?;
    crate::draft::branch_name(request.branch)?;
    if request.declaration.project != repository.project() {
        return Err(invalid("adapter import project mismatch"));
    }
    request.declaration.validate(cx)?;
    if adapter.descriptor() != &request.declaration.descriptor {
        return Err(invalid(
            "adapter descriptor does not match import declaration",
        ));
    }
    if request.message.len() > repository.draft_limits().max_message_bytes {
        return Err(Error::Limit("adapter commit message"));
    }

    let save = StagedRecordSave::new(
        options.scratch_directory,
        options.max_spool_bytes,
        options.max_records,
        cx,
    )?;
    let mut sink = FileImportSink {
        save,
        scope: cx.scope(),
        records: 0,
        failed: false,
    };
    let report = adapter.decompose(input, &mut sink, cx)?;
    check_scope(cx, &sink.scope)?;
    if sink.failed {
        return Err(invalid("file adapter ignored a record staging refusal"));
    }
    let mut trailing = [0];
    if input.read(&mut trailing, cx)? != 0 {
        return Err(invalid("file adapter left unread input bytes"));
    }
    check_scope(cx, &sink.scope)?;
    if report.records != sink.records {
        return Err(invalid("file adapter decomposition count mismatch"));
    }
    let receipt = sink.save.import(repository, request, cx)?;
    Ok((receipt, report))
}

struct FileImportSink {
    save: StagedRecordSave,
    scope: OperationScope,
    records: usize,
    failed: bool,
}
impl RecordSink for FileImportSink {
    fn record(&mut self, record: RecordRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        let result = (|| {
            check_scope(cx, &self.scope)?;
            let next = self
                .records
                .checked_add(1)
                .ok_or(Error::Limit("file adapter record count"))?;
            self.save.record(record, cx)?;
            self.records = next;
            Ok(())
        })();
        self.failed |= result.is_err();
        result
    }
}

/// Import a complete model into an empty branch, or acknowledge its exact retry.
/// All records are staged before one ordinary atomic native commit. Retained
/// request buffers remain charged for this operation's context lifetime.
/// Initial import is bounded but not a constant-memory or sparse operation.
pub fn import_new_model(
    repository: &Repository,
    request: &ImportModel<'_>,
    source: &dyn RecordSource,
    cx: &mut OperationContext<'_>,
) -> Result<Receipt> {
    cx.check()?;
    repository.check_storage_health()?;
    let capabilities = repository.local_draft_capabilities()?;
    crate::draft::branch_name(request.branch)?;
    if request.declaration.project != repository.project() {
        return Err(invalid("adapter import project mismatch"));
    }
    let limits = repository.draft_limits();
    if request.message.len() > limits.max_message_bytes {
        return Err(Error::Limit("adapter commit message"));
    }
    let manifest = codec::encode_declaration(request.declaration, cx)?;
    if manifest.len() > limits.max_value_bytes
        || manifest.len() > limits.max_commit_bytes
        || limits.max_changes == 0
    {
        return Err(Error::Limit("adapter declaration writer limits"));
    }
    cx.reserve_staging(add(manifest.len(), size_of::<Change>() + 64)?)?;
    let mut sink = ImportSink {
        scope: cx.scope(),
        limits,
        bytes: manifest.len(),
        changes: BTreeMap::new(),
        failed: false,
    };
    sink.changes.insert(
        codec::manifest_id(),
        Change {
            element: codec::manifest_id(),
            expected: None,
            value: Some(manifest),
        },
    );
    source.visit(&mut sink, cx)?;
    check_scope(cx, &sink.scope)?;
    if sink.failed {
        return Err(invalid("adapter source ignored a collector refusal"));
    }
    cx.check()?;
    cx.reserve_staging(
        sink.changes
            .len()
            .checked_mul(size_of::<Change>())
            .ok_or(Error::Limit("adapter import staging"))?,
    )?;
    cx.reserve_staging(add(request.branch.len(), request.message.len())?)?;
    let core = CommitRequest {
        branch: request.branch.into(),
        transaction: request.transaction,
        expected_head: None,
        changes: sink.changes.into_values().collect(),
        message: request.message.into(),
    };
    cx.check()?;
    // No fallible callback, allocation or deadline check follows a fresh ACK.
    let receipt = repository.commit_in_local_draft_capabilities(&core, capabilities)?;
    if receipt.replayed {
        repository.verify_draft_revision(receipt.revision, &core, limits)?;
    }
    Ok(receipt)
}

/// Prepare an ordinary core request against a privately verified generic
/// baseline. This does not write, authorize, or move a session/editor cursor.
/// Reusable cursor ownership is to be extracted from the existing session
/// engine during adapter consolidation, rather than duplicated here.
pub fn prepare_record_batch(
    snapshot: &NativeRecordSnapshot<'_>,
    batch: &RecordBatch,
    cx: &mut OperationContext<'_>,
) -> Result<CommitRequest> {
    prepare_batch_checked(snapshot, batch, cx).map(|(request, _)| request)
}

fn prepare_batch_checked(
    snapshot: &NativeRecordSnapshot<'_>,
    batch: &RecordBatch,
    cx: &mut OperationContext<'_>,
) -> Result<(CommitRequest, SnapshotSummary)> {
    snapshot.ready(cx)?;
    if batch.project != snapshot.repository.project()
        || batch.base != snapshot.revision
        || batch.declaration != snapshot.declaration_id
    {
        return Err(invalid("adapter batch baseline or declaration mismatch"));
    }
    let mut next = snapshot.summary;
    let request = {
        let repository = snapshot.repository;
        let mut pinned = None;
        project_batch(
            batch,
            snapshot.core_limits,
            snapshot.limits,
            Some(&mut next),
            cx,
            |id, cx| {
                read_point(record_envelope_cap(snapshot.limits)?, cx, |cap| {
                    // Open only after the batch preflight and the first point
                    // budget check. All preimage reads use the same snapshot.
                    if pinned.is_none() {
                        let tx = repository.db.begin_read()?;
                        snapshot
                            .capabilities
                            .check(repository.project(), crate::schema::read_profile(&tx)?)?;
                        let values = repository.revision_values_at(
                            &tx,
                            snapshot.revision,
                            batch.changes.len(),
                        )?;
                        pinned = Some((values, tx));
                    }
                    let (values, _) = pinned.as_mut().expect("batch read was opened");
                    values.value(id, cap)
                })
            },
        )?
    };
    snapshot.ready(cx)?;
    Ok((request, next))
}

fn project_batch(
    batch: &RecordBatch,
    limits: Limits,
    captured: OperationLimits,
    mut summary: Option<&mut SnapshotSummary>,
    cx: &mut OperationContext<'_>,
    mut read: impl FnMut(ElementId, &mut OperationContext<'_>) -> Result<Option<Vec<u8>>>,
) -> Result<CommitRequest> {
    crate::draft::branch_name(&batch.branch)?;
    if batch.changes.is_empty() || batch.changes.len() > limits.max_changes {
        return Err(Error::Limit("adapter batch changes"));
    }
    if batch.message.len() > limits.max_message_bytes {
        return Err(Error::Limit("adapter commit message"));
    }
    let mut encoded_bytes = 0;
    // Complete cheap preflight before retaining keys, reading or copying values.
    for change in &batch.changes {
        cx.charge_work(1)?;
        check_captured_lengths(captured, change.address.as_ref(), 0)?;
        cx.check_address(change.address.as_ref())?;
        if let Some(value) = &change.value {
            check_captured_lengths(captured, change.address.as_ref(), value.len())?;
            cx.check_record_lengths(
                change.address.namespace.len(),
                change.address.key.len(),
                value.len(),
            )?;
            let len = envelope_len(
                change.address.namespace.len(),
                change.address.key.len(),
                value.len(),
            )?;
            if len > limits.max_value_bytes {
                return Err(Error::Limit("adapter projected value bytes"));
            }
            encoded_bytes = add(encoded_bytes, len)?;
        }
    }
    if encoded_bytes > limits.max_commit_bytes {
        return Err(Error::Limit("adapter projected commit bytes"));
    }
    let overhead = batch
        .changes
        .len()
        .checked_mul(size_of::<Change>() + size_of::<ElementId>() + 64)
        .ok_or(Error::Limit("adapter batch staging"))?;
    cx.reserve_staging(add(
        encoded_bytes,
        add(overhead, add(batch.branch.len(), batch.message.len())?)?,
    )?)?;
    let mut staged = BTreeMap::new();
    for change in &batch.changes {
        let address = change.address.as_ref();
        let id = codec::record_id(address, cx)?;
        if staged.contains_key(&id) {
            return Err(invalid("duplicate or colliding adapter batch address"));
        }
        let old = read(id, cx)?;
        let checked = (|| {
            let actual = old.as_ref().map(|value| crate::draft::blob_id(value));
            if actual != change.expected_blob {
                return Err(Error::Precondition("adapter record preimage".into()));
            }
            if let Some(bytes) = &old {
                let record = codec::decode_record(id, bytes, cx)?;
                if record.address != address {
                    return Err(invalid("adapter projected address collision"));
                }
                if let Some(next) = &mut summary {
                    next.records = next
                        .records
                        .checked_sub(1)
                        .ok_or_else(|| invalid("adapter baseline record count"))?;
                    next.record_bytes = next
                        .record_bytes
                        .checked_sub(record_bytes(record)?)
                        .ok_or_else(|| invalid("adapter baseline record bytes"))?;
                }
            }
            if let (Some(next), Some(value)) = (&mut summary, &change.value) {
                next.observe(RecordRef { address, value })?;
            }
            Ok(())
        })();
        let released = old
            .as_ref()
            .map(|bytes| cx.release_staging(bytes.len()))
            .transpose();
        checked?;
        released?;
        let value = change
            .value
            .as_ref()
            .map(|value| codec::encode_record(RecordRef { address, value }, cx))
            .transpose()?;
        staged.insert(
            id,
            Change {
                element: id,
                expected: change.expected_blob,
                value,
            },
        );
    }
    if summary.is_some_and(|next| {
        next.records > captured.max_records || next.record_bytes > captured.max_record_bytes
    }) {
        return Err(Error::Limit("adapter resulting model bounds"));
    }
    cx.reserve_staging(
        staged
            .len()
            .checked_mul(size_of::<Change>())
            .ok_or(Error::Limit("adapter batch staging"))?,
    )?;
    Ok(CommitRequest {
        branch: batch.branch.clone(),
        transaction: batch.transaction,
        expected_head: Some(batch.base),
        changes: staged.into_values().collect(),
        message: batch.message.clone(),
    })
}

/// Recover a retained structured edit without opening the complete model.
/// A hit verifies the declaration, exact affected preimages and resulting
/// immutable root in one read transaction. A miss gives no baseline evidence.
pub fn recover_retained_record_batch(
    repository: &Repository,
    batch: &RecordBatch,
    expected: LocalDraftCapabilities,
    cx: &mut OperationContext<'_>,
) -> Result<Option<Receipt>> {
    let staging = cx.work().staging_bytes;
    let result = recover_record_batch_at_current_storage(repository, batch, expected, cx);
    cx.release_staging(cx.work().staging_bytes - staging)?;
    result
}

fn recover_record_batch_at_current_storage(
    repository: &Repository,
    batch: &RecordBatch,
    expected: LocalDraftCapabilities,
    cx: &mut OperationContext<'_>,
) -> Result<Option<Receipt>> {
    cx.check()?;
    let tx = repository.db.begin_read()?;
    let profile = crate::schema::read_profile(&tx)?;
    expected.check(repository.project(), profile)?;
    if batch.project != repository.project() {
        return Err(invalid("adapter batch belongs to another project"));
    }
    if tx
        .open_table(crate::repository::META)?
        .get("project")?
        .is_none_or(|row| row.value() != repository.project().as_bytes())
    {
        return Err(Error::Integrity(
            "repository project identity changed".into(),
        ));
    }
    crate::ref_namespace::ensure_model_read(&tx, profile, batch.transaction)?;
    {
        let transactions = tx.open_table(crate::repository::TRANSACTIONS)?;
        if transactions
            .get(batch.transaction.as_bytes().as_slice())?
            .is_none()
        {
            return Ok(None);
        }
    }
    let limits = repository.draft_limits();
    if batch.changes.is_empty() || batch.changes.len() > limits.max_changes {
        return Err(Error::Limit("adapter batch changes"));
    }
    let mut values =
        repository.revision_values_at(&tx, batch.base, add(batch.changes.len(), 1)?)?;
    let manifest = read_point(cx.remaining_metadata_bytes(), cx, |cap| {
        values.value(codec::manifest_id(), cap)
    })?
    .ok_or_else(|| invalid("missing generic adapter declaration"))?;
    let (id, declaration) = decode_revision_declaration(repository.project(), &manifest, cx)?;
    if id != batch.declaration {
        return Err(invalid("adapter batch baseline or declaration mismatch"));
    }
    if !declaration.descriptor.incremental
        || declaration.descriptor.reconstruction != ReconstructionKind::ExactRecords
    {
        return Err(invalid(
            "editor edits require an incremental structured adapter",
        ));
    }
    cx.release_staging(manifest.len())?;
    drop(manifest);
    let request = project_batch(batch, limits, cx.limits(), None, cx, |id, cx| {
        read_point(record_envelope_cap(cx.limits())?, cx, |cap| {
            values.value(id, cap)
        })
    })?;
    let receipt = verify_prepared_receipt(repository, &tx, &request, expected, cx)?;
    if receipt.is_none() {
        return Err(Error::Integrity(
            "retained record receipt disappeared in a pinned read".into(),
        ));
    }
    Ok(receipt)
}

/// Recheck for a receipt after an earlier miss and full baseline verification.
/// The request must have been prepared against that verified baseline.
pub fn recover_prepared_record_batch(
    repository: &Repository,
    request: &CommitRequest,
    expected: LocalDraftCapabilities,
    cx: &OperationContext<'_>,
) -> Result<Option<Receipt>> {
    cx.check()?;
    let tx = repository.db.begin_read()?;
    verify_prepared_receipt(repository, &tx, request, expected, cx)
}

fn verify_prepared_receipt(
    repository: &Repository,
    tx: &redb::ReadTransaction,
    request: &CommitRequest,
    expected: LocalDraftCapabilities,
    cx: &OperationContext<'_>,
) -> Result<Option<Receipt>> {
    cx.check()?;
    let fingerprint = ContentId::hash(&crate::draft::request_bytes(
        repository.project(),
        request,
        repository.draft_limits(),
    )?);
    let receipt =
        repository.retained_draft_receipt_at(tx, request, fingerprint, None, Some(expected))?;
    if let Some(receipt) = &receipt {
        repository.verify_model_revision_at(
            tx,
            receipt.revision,
            request.into(),
            fingerprint,
            None,
            crate::draft_replay::DraftProof::Cooperative(&|| cx.check()),
        )?;
    }
    cx.check()?;
    Ok(receipt)
}

/// Atomically apply a generic batch with the baseline's full captured format.
/// This stateless helper does not advance an editor/session cursor or claim
/// semantic validity. Historical exact retries use the original baseline.
pub fn commit_record_batch(
    snapshot: &NativeRecordSnapshot<'_>,
    batch: &RecordBatch,
    cx: &mut OperationContext<'_>,
) -> Result<Receipt> {
    let request = prepare_record_batch(snapshot, batch, cx)?;
    snapshot.ready(cx)?;
    let receipt = snapshot
        .repository
        .commit_in_local_draft_capabilities(&request, snapshot.capabilities)?;
    if receipt.replayed {
        snapshot.repository.verify_draft_revision(
            receipt.revision,
            &request,
            snapshot.core_limits,
        )?;
    }
    Ok(receipt)
}

#[cfg(test)]
mod declaration_tests {
    use super::*;
    use crate::{
        ProjectId,
        adapter::{Cancellation, Clock},
    };
    use std::{cell::Cell, time::Duration};

    struct TestClock;
    impl Clock for TestClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }

    struct Cancel(Cell<bool>);
    impl Cancellation for Cancel {
        fn is_cancelled(&self) -> bool {
            self.0.get()
        }
    }

    #[test]
    fn cancelled_declaration_read_does_not_report_invalid_storage() {
        let project = ProjectId::from_bytes([1; 16]);
        let cancel = Cancel(Cell::new(false));
        let mut cx =
            OperationContext::new(OperationLimits::default(), &TestClock, &cancel).unwrap();
        cancel.0.set(true);
        assert!(matches!(
            decode_revision_declaration(project, b"invalid declaration", &mut cx),
            Err(Error::Invalid(detail)) if detail == super::super::context::CANCELLED
        ));
        cancel.0.set(false);
        assert!(matches!(
            decode_revision_declaration(project, b"invalid declaration", &mut cx),
            Err(Error::Integrity(_))
        ));
    }
}
