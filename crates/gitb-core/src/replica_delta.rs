// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable delta of one native LocalDraft revision closure against a verified base.

use crate::{
    ContentId, Error, MaintenanceLimits, ModelTransferScope, ProjectId, Repository, Result,
    RevisionEnvelope, VerificationReport, codec,
    merge_store::{NativeGraph, project},
    native_write::NativeWrite,
    repository::{META, OBJECTS, REFS, TRANSACTIONS, branch_name, read_head},
    revision_graph::{GraphLimits, GraphReport, GraphResult, walk_ancestor_prefix},
    schema::{self, Profile, REF_EVENTS},
    verification::{IntegrityTables, verify_selected_tables_then},
};
use redb::{Durability, ReadTransaction, ReadableTable};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    path::Path,
    time::Instant,
};

const MAGIC: &[u8; 8] = b"GBDEL\0\x01\0";
pub const DELTA_HEADER_BYTES: usize = 89;
const END: u8 = 0;
const OBJECT: u8 = 1;

#[derive(Clone, Copy, Debug, Serialize)]
pub struct DeltaSelection {
    pub project: ProjectId,
    pub base: ContentId,
    pub head: ContentId,
    pub dag: bool,
}

/// Inspect a canonical fixed-size delta header. Object and closure verification
/// still requires the complete artifact and the recipient's base.
pub fn inspect_local_delta_header(header: &[u8; DELTA_HEADER_BYTES]) -> Result<DeltaSelection> {
    Wire::new(MaintenanceLimits::default()).read_selection(&mut header.as_slice())
}

pub const MAX_DELTA_BASE_CANDIDATES: usize = 256;

/// A recipient's revision hints. This is neither proof of possession nor
/// authorization to transmit data. The importer still verifies native closure.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeltaBaseOffer {
    pub version: u8,
    pub project: ProjectId,
    pub dag: bool,
    pub candidates: Vec<ContentId>,
}

impl DeltaBaseOffer {
    pub(crate) fn candidate_set(
        &self,
        source: ProjectId,
        dag: bool,
    ) -> Result<BTreeSet<ContentId>> {
        if self.version != 1 || self.candidates.is_empty() {
            return Err(Error::Invalid("invalid delta base offer".into()));
        }
        if self.project != source {
            return Err(Error::Invalid("delta base offer project mismatch".into()));
        }
        if dag && !self.dag {
            return Err(Error::Invalid(
                "delta base offer requires a DAG-capable recipient".into(),
            ));
        }
        if self.candidates.len() > MAX_DELTA_BASE_CANDIDATES {
            return Err(Error::Limit("delta base offer candidates"));
        }
        let candidates: BTreeSet<_> = self.candidates.iter().copied().collect();
        if candidates.len() != self.candidates.len() {
            return Err(Error::Invalid(
                "duplicate revision in delta base offer".into(),
            ));
        }
        Ok(candidates)
    }
}

/// An exact base or a list of recipient hints for one model delta.
#[derive(Clone, Copy, Debug)]
pub enum DeltaBase<'a> {
    Explicit(ContentId),
    Offered(&'a DeltaBaseOffer),
}

#[derive(Clone, Copy, Debug)]
pub struct DeltaExportRequest<'a> {
    pub branch: &'a str,
    pub base: DeltaBase<'a>,
    pub expected_head: ContentId,
    pub scope: ModelTransferScope,
}

/// Select a branch tip or a retained ancestor from one read-only snapshot.
#[derive(Clone, Copy, Debug)]
pub struct ReadOnlyDeltaRequest<'a> {
    pub branch: &'a str,
    pub head: Option<ContentId>,
    pub offer: &'a DeltaBaseOffer,
    pub scope: ModelTransferScope,
}

fn received_delta_ref(head: ContentId) -> String {
    format!("received/closure/{head}")
}

fn delta_branch_head<T: ReadableTable<&'static str, &'static [u8]>>(
    refs: &T,
    branch: &str,
) -> Result<Option<ContentId>> {
    let head = refs
        .get(branch)?
        .ok_or_else(|| Error::BranchMissing(branch.into()))?;
    read_head(head.value())
}

pub(crate) fn search_limits(limits: MaintenanceLimits) -> GraphLimits {
    let mut graph = GraphLimits::default();
    let addressable = |count| usize::try_from(count).unwrap_or(usize::MAX);
    graph.max_revisions = graph
        .max_revisions
        .min(addressable(limits.max_transactions))
        .min(addressable(limits.max_objects));
    graph.max_edges = graph.max_edges.min(addressable(limits.max_revision_edges));
    graph.max_revision_bytes = graph.max_revision_bytes.min(addressable(limits.max_bytes));
    graph.max_pending_work = graph.max_pending_work.min(limits.max_pending_work);
    graph.max_scratch_bytes = graph
        .max_scratch_bytes
        .min(addressable(limits.max_scratch_bytes));
    graph.max_duration = graph.max_duration.min(limits.max_duration);
    graph
}

#[derive(Debug, Serialize)]
pub struct DeltaExport {
    #[serde(flatten)]
    pub selection: DeltaSelection,
    pub checksum: ContentId,
    pub bundle_bytes: u64,
    pub objects: u64,
}

#[derive(Debug, Serialize)]
pub struct DeltaImport {
    #[serde(flatten)]
    pub selection: DeltaSelection,
    pub checksum: ContentId,
    pub bundle_bytes: u64,
    pub objects: u64,
    pub objects_inserted: u64,
    pub receipts_inserted: u64,
    pub received_ref: String,
    pub ref_created: bool,
    pub verification: VerificationReport,
}

/// A verified wire frame. Observations are provisional until inspection
/// completes; they do not prove the selected revision closure.
#[derive(Clone, Copy, Debug)]
pub struct DeltaFrame {
    pub offset: u64,
    pub length: u64,
    pub hash: ContentId,
    pub object: Option<ContentId>,
}

/// Inspect the canonical wire artifact without a repository or writer.
pub fn inspect_local_delta(
    input: &mut impl Read,
    limits: MaintenanceLimits,
    mut visit: impl FnMut(DeltaFrame) -> Result<()>,
) -> Result<DeltaExport> {
    let mut wire = Wire::new(limits);
    let selection = wire.read_selection(input)?;
    visit(DeltaFrame {
        offset: 0,
        length: wire.bytes,
        hash: ContentId::from_bytes(wire.hash.clone().finalize().into()),
        object: None,
    })?;
    let (objects, checksum) = scan_rows(&mut wire, input, None, |offset, id, bytes, _| {
        let mut hash = Sha256::new();
        hash.update([OBJECT]);
        hash.update(id.as_bytes());
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
        visit(DeltaFrame {
            offset,
            length: 41 + bytes.len() as u64,
            hash: ContentId::from_bytes(hash.finalize().into()),
            object: Some(id),
        })
    })?;
    let mut hash = Sha256::new();
    hash.update([END]);
    hash.update(checksum.as_bytes());
    visit(DeltaFrame {
        offset: wire.bytes - 33,
        length: 33,
        hash: ContentId::from_bytes(hash.finalize().into()),
        object: None,
    })?;
    wire.limits.deadline(wire.start)?;
    Ok(DeltaExport {
        selection,
        checksum,
        bundle_bytes: wire.bytes,
        objects,
    })
}

struct Wire {
    limits: MaintenanceLimits,
    start: Instant,
    hash: Sha256,
    bytes: u64,
}

impl Wire {
    fn new(limits: MaintenanceLimits) -> Self {
        Self {
            limits,
            start: Instant::now(),
            hash: Sha256::new(),
            bytes: 0,
        }
    }

    fn charge(&mut self, bytes: u64) -> Result<()> {
        self.limits.deadline(self.start)?;
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .ok_or(Error::Limit("delta bundle bytes"))?;
        if self.bytes > self.limits.max_bytes {
            return Err(Error::Limit("delta bundle bytes"));
        }
        Ok(())
    }

    fn write(&mut self, output: &mut impl Write, bytes: &[u8]) -> Result<()> {
        self.charge(bytes.len() as u64)?;
        output.write_all(bytes)?;
        self.hash.update(bytes);
        Ok(())
    }

    fn read<const N: usize>(&mut self, input: &mut impl Read) -> Result<[u8; N]> {
        let mut bytes = [0; N];
        self.read_into(input, &mut bytes)?;
        Ok(bytes)
    }

    fn read_into(&mut self, input: &mut impl Read, bytes: &mut [u8]) -> Result<()> {
        self.charge(bytes.len() as u64)?;
        input.read_exact(bytes)?;
        self.hash.update(bytes);
        Ok(())
    }

    fn finish(&mut self) -> Result<ContentId> {
        self.charge(32)?;
        Ok(ContentId::from_bytes(
            std::mem::take(&mut self.hash).finalize().into(),
        ))
    }

    fn write_selection(
        &mut self,
        output: &mut impl Write,
        selection: DeltaSelection,
    ) -> Result<()> {
        self.write(output, MAGIC)?;
        self.write(output, selection.project.as_bytes())?;
        self.write(output, &[u8::from(selection.dag)])?;
        self.write(output, selection.base.as_bytes())?;
        self.write(output, selection.head.as_bytes())
    }

    fn read_selection(&mut self, input: &mut impl Read) -> Result<DeltaSelection> {
        if &self.read::<8>(input)? != MAGIC {
            return Err(Error::Invalid("unsupported delta bundle version".into()));
        }
        let project = ProjectId::from_bytes(self.read(input)?);
        let dag = match self.read(input)? {
            [0] => false,
            [1] => true,
            _ => {
                return Err(Error::Invalid(
                    "unknown delta bundle graph capability".into(),
                ));
            }
        };
        let base = ContentId::from_bytes(self.read(input)?);
        let head = ContentId::from_bytes(self.read(input)?);
        Ok(DeltaSelection {
            project,
            base,
            head,
            dag,
        })
    }

    fn read_object(&mut self, input: &mut impl Read, buffer: &mut Vec<u8>) -> Result<()> {
        let size = u64::from_be_bytes(self.read(input)?);
        if size > self.limits.max_object_bytes || size > self.limits.max_bytes - self.bytes {
            return Err(Error::Limit("delta object bytes"));
        }
        let size = usize::try_from(size).map_err(|_| Error::Limit("delta object size"))?;
        buffer.clear();
        buffer
            .try_reserve(size)
            .map_err(|_| Error::Limit("delta object allocation"))?;
        buffer.resize(size, 0);
        self.read_into(input, buffer)
    }
}

fn visit_difference(
    base: &impl ReadableTable<&'static [u8], &'static [u8]>,
    head: &impl ReadableTable<&'static [u8], &'static [u8]>,
    limits: MaintenanceLimits,
    start: Instant,
    mut visit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<u64> {
    let mut count = 0;
    let mut baseline = base.iter()?;
    let mut candidate = baseline.next().transpose()?;
    for row in head.iter()? {
        limits.deadline(start)?;
        let (key, _) = row?;
        let key = key.value();
        while candidate
            .as_ref()
            .is_some_and(|(base, _)| base.value() < key)
        {
            limits.deadline(start)?;
            candidate = baseline.next().transpose()?;
        }
        if candidate
            .as_ref()
            .is_none_or(|(base, _)| base.value() != key)
        {
            visit(key)?;
            count += 1;
        }
    }
    Ok(count)
}

impl Repository {
    /// Offer a bounded recent ancestry prefix for one local branch. Reads
    /// revision envelopes from a single snapshot and never traverses model blobs.
    pub fn offer_delta_bases(
        &self,
        branch: &str,
        limit: usize,
        limits: GraphLimits,
    ) -> Result<GraphResult<DeltaBaseOffer>> {
        self.offer_delta_bases_for_branches(&[branch], limit, limits)
    }

    /// Offer one bounded ancestry prefix from several pinned local heads.
    /// Every distinct head is included before walking its parents.
    pub fn offer_delta_bases_for_branches(
        &self,
        branches: &[&str],
        limit: usize,
        limits: GraphLimits,
    ) -> Result<GraphResult<DeltaBaseOffer>> {
        let started = Instant::now();
        if !(1..=MAX_DELTA_BASE_CANDIDATES).contains(&limit) {
            return Err(Error::Limit("delta base offer candidates"));
        }
        if !(1..=MAX_DELTA_BASE_CANDIDATES).contains(&branches.len()) {
            return Err(Error::Limit("delta base offer branches"));
        }
        for branch in branches {
            branch_name(branch)?;
        }
        let read = self.db.begin_read()?;
        let profile = schema::read_profile(&read)?;
        if profile.base() != Profile::Draft {
            return Err(Error::Invalid(
                "delta base offer requires LocalDraft storage".into(),
            ));
        }
        project(&read.open_table(META)?, self)?;
        let refs = read.open_table(REFS)?;
        let mut heads = Vec::new();
        let mut seen = BTreeSet::new();
        for branch in branches {
            let head = delta_branch_head(&refs, branch)?
                .ok_or_else(|| Error::Invalid("cannot offer bases from an empty branch".into()))?;
            if seen.insert(head) {
                if heads.len() == limit {
                    return Err(Error::Limit(
                        "delta base offer requires room for every distinct head",
                    ));
                }
                heads.push(head);
            }
        }
        Self::delta_ancestry_prefix(
            &read,
            self.project(),
            profile,
            &heads,
            limit,
            limits,
            started,
        )
    }

    /// Observe a bounded ancestry prefix of one configured source branch.
    /// This is a checked revision observation, not a complete closure audit.
    pub fn read_only_delta_offer(
        path: &Path,
        branch: &str,
        scope: ModelTransferScope,
        project_id: ProjectId,
        recipient_dag: bool,
        limit: usize,
        limits: MaintenanceLimits,
    ) -> Result<DeltaBaseOffer> {
        let started = Instant::now();
        if !(1..=MAX_DELTA_BASE_CANDIDATES).contains(&limit) {
            return Err(Error::Limit("delta base offer candidates"));
        }
        branch_name(branch)?;
        let (_database, read, check) = crate::storage_status::verified_read_snapshot(path)?;
        if check.project != project_id {
            return Err(Error::Invalid("delta source project mismatch".into()));
        }
        let profile = schema::read_profile(&read)?;
        scope.check_source(profile)?;
        if profile.has_dag() && !recipient_dag {
            return Err(Error::Invalid(
                "delta source requires a DAG-capable recipient".into(),
            ));
        }
        let head = delta_branch_head(&read.open_table(REFS)?, branch)?
            .ok_or_else(|| Error::Invalid("cannot offer bases from an empty branch".into()))?;
        Self::delta_ancestry_prefix(
            &read,
            project_id,
            profile,
            &[head],
            limit,
            search_limits(limits),
            started,
        )
        .map(|prefix| prefix.value)
    }

    fn delta_ancestry_prefix(
        read: &ReadTransaction,
        project: ProjectId,
        profile: Profile,
        heads: &[ContentId],
        limit: usize,
        limits: GraphLimits,
        started: Instant,
    ) -> Result<GraphResult<DeltaBaseOffer>> {
        let mut store = NativeGraph {
            table: read.open_table(OBJECTS)?,
            dag: profile.has_dag(),
            started,
        };
        let mut candidates = Vec::new();
        candidates
            .try_reserve_exact(limit)
            .map_err(|_| Error::Limit("delta base offer allocation"))?;
        let report = walk_ancestor_prefix(&mut store, project, heads, limits, |id| {
            candidates.push(id);
            candidates.len() < limit
        })?;
        Ok(GraphResult {
            value: DeltaBaseOffer {
                version: 1,
                project,
                dag: profile.has_dag(),
                candidates,
            },
            report,
        })
    }

    /// Find the first offered revision with its exact local received reference
    /// and canonical receipt. The caller can reuse that retained observation.
    pub fn first_received_delta(&self, candidates: &[ContentId]) -> Result<Option<ContentId>> {
        if candidates.len() > MAX_DELTA_BASE_CANDIDATES {
            return Err(Error::Limit("received delta candidates"));
        }
        let read = self.db.begin_read()?;
        let profile = schema::read_profile(&read)?;
        ModelTransferScope::ModelOnly.check_source(profile)?;
        project(&read.open_table(META)?, self)?;
        let refs = read.open_table(REFS)?;
        for &id in candidates {
            let name = received_delta_ref(id);
            let Some(row) = refs.get(name.as_str())? else {
                continue;
            };
            if read_head(row.value())? != Some(id) {
                return Err(Error::Integrity("received delta reference mismatch".into()));
            }
            let revision =
                crate::merge_store::envelope(&read.open_table(OBJECTS)?, id, profile.has_dag())?;
            let receipts = read.open_table(TRANSACTIONS)?;
            let receipt = receipts.get(revision.transaction().as_bytes().as_slice())?;
            let mut expected = [0; 64];
            expected[..32].copy_from_slice(revision.request().as_bytes());
            expected[32..].copy_from_slice(id.as_bytes());
            if revision.project() != self.project()
                || receipt.is_none_or(|row| row.value() != expected)
            {
                return Err(Error::Integrity("received delta receipt mismatch".into()));
            }
            return Ok(Some(id));
        }
        Ok(None)
    }

    /// Write a canonical bundle containing the selected head closure minus the
    /// base closure. The caller must discard incomplete output on failure.
    pub fn export_local_delta(
        &self,
        branch: &str,
        base: ContentId,
        expected_head: ContentId,
        output: &mut impl Write,
        limits: MaintenanceLimits,
    ) -> Result<DeltaExport> {
        self.export_local_delta_scoped(
            DeltaExportRequest {
                branch,
                base: DeltaBase::Explicit(base),
                expected_head,
                scope: ModelTransferScope::Standard,
            },
            output,
            limits,
        )
        .map(|(bundle, _)| bundle)
    }

    /// Choose the nearest offered revision reachable from the exact source
    /// head, then export from the same pinned source snapshot.
    pub fn export_local_delta_for_offer(
        &self,
        branch: &str,
        offer: &DeltaBaseOffer,
        expected_head: ContentId,
        output: &mut impl Write,
        limits: MaintenanceLimits,
    ) -> Result<(DeltaExport, GraphReport)> {
        let (bundle, report) = self.export_local_delta_scoped(
            DeltaExportRequest {
                branch,
                base: DeltaBase::Offered(offer),
                expected_head,
                scope: ModelTransferScope::Standard,
            },
            output,
            limits,
        )?;
        Ok((
            bundle,
            report.expect("offered delta base always reports its search"),
        ))
    }

    /// Write the selected model delta with explicit source scope. The model
    /// wire format is shared by all source capabilities. Event evidence
    /// travels through the separate full-history exchange path.
    pub fn export_local_delta_scoped(
        &self,
        request: DeltaExportRequest<'_>,
        output: &mut impl Write,
        limits: MaintenanceLimits,
    ) -> Result<(DeltaExport, Option<GraphReport>)> {
        let wire = Wire::new(limits);
        branch_name(request.branch)?;
        let read = self.db.begin_read()?;
        let profile = schema::read_profile(&read)?;
        request.scope.check_source(profile)?;
        if delta_branch_head(&read.open_table(REFS)?, request.branch)?
            != Some(request.expected_head)
        {
            return Err(Error::HeadChanged);
        }
        project(&read.open_table(META)?, self)?;
        Self::export_pinned_delta(
            &read,
            self.project(),
            profile,
            request.expected_head,
            request.base,
            output,
            wire,
        )
    }

    /// Export from a fixed branch without opening a repairing or mutable backend.
    /// A requested historical head must be reachable from the pinned branch tip.
    pub fn export_read_only_delta(
        path: &Path,
        request: ReadOnlyDeltaRequest<'_>,
        output: &mut impl Write,
        limits: MaintenanceLimits,
    ) -> Result<DeltaExport> {
        let wire = Wire::new(limits);
        branch_name(request.branch)?;
        let (_database, read, check) = crate::storage_status::verified_read_snapshot(path)?;
        if request.offer.project != check.project {
            return Err(Error::Invalid("delta source project mismatch".into()));
        }
        let profile = schema::read_profile(&read)?;
        request.scope.check_source(profile)?;
        let tip = delta_branch_head(&read.open_table(REFS)?, request.branch)?
            .ok_or_else(|| Error::Invalid("cannot export a delta from an empty branch".into()))?;
        let head = request.head.unwrap_or(tip);
        if head != tip {
            let mut graph = NativeGraph {
                table: read.open_table(OBJECTS)?,
                dag: profile.has_dag(),
                started: wire.start,
            };
            let mut found = false;
            walk_ancestor_prefix(
                &mut graph,
                check.project,
                &[tip],
                search_limits(limits),
                |id| {
                    found = id == head;
                    !found
                },
            )?;
            if !found {
                return Err(Error::Invalid(
                    "requested revision is outside the served branch ancestry".into(),
                ));
            }
        }
        Self::export_pinned_delta(
            &read,
            check.project,
            profile,
            head,
            DeltaBase::Offered(request.offer),
            output,
            wire,
        )
        .map(|(report, _)| report)
    }

    fn export_pinned_delta(
        read: &ReadTransaction,
        project_id: ProjectId,
        profile: Profile,
        expected_head: ContentId,
        base: DeltaBase<'_>,
        output: &mut impl Write,
        mut wire: Wire,
    ) -> Result<(DeltaExport, Option<GraphReport>)> {
        let limits = wire.limits;
        let (base, report) = match base {
            DeltaBase::Explicit(base) => (base, None),
            DeltaBase::Offered(offer) => {
                let candidates = offer.candidate_set(project_id, profile.has_dag())?;
                let mut store = NativeGraph {
                    table: read.open_table(OBJECTS)?,
                    dag: profile.has_dag(),
                    started: wire.start,
                };
                let mut selected = None;
                let report = walk_ancestor_prefix(
                    &mut store,
                    project_id,
                    &[expected_head],
                    search_limits(limits),
                    |id| {
                        if candidates.contains(&id) {
                            selected = Some(id);
                        }
                        selected.is_none()
                    },
                )?;
                let base = selected.ok_or_else(|| {
                    Error::Invalid("no offered delta base is in source ancestry".into())
                })?;
                (base, Some(report))
            }
        };
        let selection = DeltaSelection {
            project: project_id,
            base,
            head: expected_head,
            dag: profile.has_dag(),
        };
        let tables = || -> Result<_> {
            Ok(IntegrityTables {
                source_ref_events: None,
                objects: read.open_table(OBJECTS)?,
                transactions: read.open_table(TRANSACTIONS)?,
                ref_events: profile
                    .has_ref_events()
                    .then(|| read.open_table(REF_EVENTS))
                    .transpose()?,
            })
        };
        let objects = read.open_table(OBJECTS)?;
        let start = wire.start;
        let count = if base == expected_head {
            verify_selected_tables_then(
                tables()?,
                selection.project,
                selection.dag,
                &[base],
                limits,
                start,
                |_, _| wire.write_selection(output, selection),
            )?;
            0
        } else {
            verify_selected_tables_then(
                tables()?,
                selection.project,
                selection.dag,
                &[base],
                limits,
                start,
                |base_set, _| {
                    verify_selected_tables_then(
                        tables()?,
                        selection.project,
                        selection.dag,
                        &[expected_head],
                        limits,
                        start,
                        |head_set, _| {
                            wire.write_selection(output, selection)?;
                            visit_difference(base_set, head_set, limits, start, |key| {
                                let row = objects.get(key)?.ok_or_else(|| {
                                    Error::Integrity("verified delta object is missing".into())
                                })?;
                                let bytes = row.value();
                                wire.write(output, &[OBJECT])?;
                                wire.write(output, key)?;
                                wire.write(output, &(bytes.len() as u64).to_be_bytes())?;
                                wire.write(output, bytes)
                            })
                        },
                    )
                },
            )?
        };
        wire.write(output, &[END])?;
        let checksum = wire.finish()?;
        output.write_all(checksum.as_bytes())?;
        Ok((
            DeltaExport {
                selection,
                checksum,
                bundle_bytes: wire.bytes,
                objects: count,
            },
            report,
        ))
    }

    /// Receive a complete local delta atomically, leaving the working model refs in place.
    /// A checksum identifies the exact artifact and carries no author identity.
    pub fn import_local_delta(
        &self,
        input: &mut impl Read,
        expected_checksum: Option<ContentId>,
        limits: MaintenanceLimits,
    ) -> Result<DeltaImport> {
        self.import_local_delta_with_wire_limits(input, expected_checksum, limits, limits)
    }

    /// Receive a delta with separate caps for the transmitted rows and native
    /// closure verification. The closure can contain many more bytes than
    /// the wire artifact. No wire budget can widen a native budget.
    pub fn import_local_delta_with_wire_limits(
        &self,
        input: &mut impl Read,
        expected_checksum: Option<ContentId>,
        limits: MaintenanceLimits,
        mut wire_limits: MaintenanceLimits,
    ) -> Result<DeltaImport> {
        wire_limits.max_bytes = wire_limits.max_bytes.min(limits.max_bytes);
        wire_limits.max_objects = wire_limits.max_objects.min(limits.max_objects);
        wire_limits.max_object_bytes = wire_limits.max_object_bytes.min(limits.max_object_bytes);
        wire_limits.max_transactions = wire_limits.max_transactions.min(limits.max_transactions);
        wire_limits.max_duration = wire_limits.max_duration.min(limits.max_duration);
        let mut wire = Wire::new(wire_limits);
        let selection = wire.read_selection(input)?;
        if selection.project != self.project() {
            return Err(Error::Invalid("delta project mismatch".into()));
        }
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        tx.set_two_phase_commit(true);
        let profile = schema::write_profile(&tx)?;
        if profile.base() != Profile::Draft || (selection.dag && !profile.has_dag()) {
            return Err(Error::Invalid(
                "delta target requires compatible LocalDraft storage".into(),
            ));
        }
        if tx
            .open_table(META)?
            .get("project")?
            .is_none_or(|row| row.value() != selection.project.as_bytes())
        {
            return Err(Error::Integrity(
                "delta target project identity changed".into(),
            ));
        }
        let received_ref = received_delta_ref(selection.head);
        let existing = tx
            .open_table(REFS)?
            .get(received_ref.as_str())?
            .map(|row| read_head(row.value()))
            .transpose()?;
        let ref_created = match existing {
            None => true,
            Some(Some(head)) if head == selection.head => false,
            Some(_) => return Err(Error::HeadChanged),
        };
        limits.counts(0, u64::from(ref_created), 0)?;
        // The pinned baseline must already exist, independently of the delta.
        // Use a read transaction so its tables can stay pinned across staging.
        let read = self.db.begin_read()?;
        let start = wire.start;
        let (staged, verification) = verify_selected_tables_then(
            IntegrityTables {
                source_ref_events: None,
                objects: read.open_table(OBJECTS)?,
                transactions: read.open_table(TRANSACTIONS)?,
                ref_events: profile
                    .has_ref_events()
                    .then(|| read.open_table(REF_EVENTS))
                    .transpose()?,
            },
            selection.project,
            selection.dag,
            &[selection.base],
            limits,
            start,
            |base_set, _| {
                let staged = stage(&tx, profile, &mut wire, input, expected_checksum)?;
                let verification = verify_selected_tables_then(
                    IntegrityTables {
                        source_ref_events: None,
                        objects: tx.open_table(OBJECTS)?,
                        transactions: tx.open_table(TRANSACTIONS)?,
                        ref_events: profile
                            .has_ref_events()
                            .then(|| tx.open_table(REF_EVENTS))
                            .transpose()?,
                    },
                    selection.project,
                    selection.dag,
                    &[selection.head],
                    limits,
                    start,
                    |head_set, report| {
                        // Compare the exact sorted ID stream without keeping every
                        // transmitted ID resident or admitting unrelated objects.
                        let mut expected = Sha256::new();
                        let count = visit_difference(base_set, head_set, limits, start, |key| {
                            expected.update(key);
                            Ok(())
                        })?;
                        let expected: [u8; 32] = expected.finalize().into();
                        if staged.objects != count || staged.ids != expected {
                            return Err(Error::Integrity(
                                "delta rows do not match the selected difference".into(),
                            ));
                        }
                        Ok(report)
                    },
                )?;
                Ok((staged, verification))
            },
        )?;
        drop(read);
        if ref_created {
            tx.open_table(REFS)?
                .insert(received_ref.as_str(), selection.head.as_bytes().as_slice())?;
        }
        limits.deadline(start)?;
        if ref_created || staged.objects_inserted != 0 || staged.receipts_inserted != 0 {
            tx.commit()?;
        }
        Ok(DeltaImport {
            selection,
            checksum: staged.checksum,
            bundle_bytes: wire.bytes,
            objects: staged.objects,
            objects_inserted: staged.objects_inserted,
            receipts_inserted: staged.receipts_inserted,
            received_ref,
            ref_created,
            verification,
        })
    }
}

struct Staged {
    checksum: ContentId,
    ids: [u8; 32],
    objects: u64,
    objects_inserted: u64,
    receipts_inserted: u64,
}

fn stage(
    tx: &NativeWrite,
    profile: Profile,
    wire: &mut Wire,
    input: &mut impl Read,
    expected_checksum: Option<ContentId>,
) -> Result<Staged> {
    let mut objects = tx.open_table(OBJECTS)?;
    let mut receipts = tx.open_table(TRANSACTIONS)?;
    let mut ids = Sha256::new();
    let mut objects_inserted = 0;
    let mut receipts_inserted = 0;
    let (count, checksum) = scan_rows(wire, input, expected_checksum, |_, id, bytes, revision| {
        let object_key = id.as_bytes().as_slice();
        ids.update(object_key);
        if let Some(revision) = revision {
            let transaction = revision.transaction();
            crate::ref_namespace::ensure_model_write(tx, profile, transaction)?;
            // A canonical model receipt is derived losslessly from its revision.
            let mut receipt = [0; 64];
            receipt[..32].copy_from_slice(revision.request().as_bytes());
            receipt[32..].copy_from_slice(object_key);
            let key = transaction.as_bytes().as_slice();
            if let Some(existing) = receipts.get(key)? {
                if existing.value() != receipt {
                    return Err(Error::TransactionReused);
                }
            } else {
                receipts.insert(key, receipt.as_slice())?;
                receipts_inserted += 1;
            }
        }
        if let Some(existing) = objects.get(object_key)? {
            if existing.value() != bytes {
                return Err(Error::Integrity(
                    "delta object differs from stored bytes".into(),
                ));
            }
        } else {
            objects.insert(object_key, bytes)?;
            objects_inserted += 1;
        }
        Ok(())
    })?;
    Ok(Staged {
        checksum,
        ids: ids.finalize().into(),
        objects: count,
        objects_inserted,
        receipts_inserted,
    })
}

fn scan_rows(
    wire: &mut Wire,
    input: &mut impl Read,
    expected_checksum: Option<ContentId>,
    mut visit: impl FnMut(u64, ContentId, &[u8], Option<RevisionEnvelope>) -> Result<()>,
) -> Result<(u64, ContentId)> {
    let mut previous = None;
    let mut count = 0;
    let mut revisions = 0;
    let mut bytes = Vec::new();
    loop {
        let offset = wire.bytes;
        match wire.read(input)? {
            [END] => break,
            [OBJECT] => {}
            _ => return Err(Error::Invalid("unknown delta frame kind".into())),
        }
        count += 1;
        wire.limits.counts(count, 0, revisions)?;
        let id = ContentId::from_bytes(wire.read(input)?);
        if previous.is_some_and(|previous| previous >= id) {
            return Err(Error::Invalid(
                "delta object IDs are not strictly ordered".into(),
            ));
        }
        previous = Some(id);
        wire.read_object(input, &mut bytes)?;
        if ContentId::hash(&bytes) != id {
            return Err(Error::Integrity("delta object hash mismatch".into()));
        }
        let revision = match bytes.get(3).copied() {
            Some(codec::BLOB | codec::NODE) => None,
            Some(codec::REVISION | codec::MERGE_REVISION) => {
                revisions += 1;
                wire.limits.counts(count, 0, revisions)?;
                Some(RevisionEnvelope::decode(&bytes)?)
            }
            _ => return Err(Error::Invalid("unknown delta object kind".into())),
        };
        visit(offset, id, &bytes, revision)?;
    }
    let checksum = wire.finish()?;
    let mut trailer = [0; 32];
    input.read_exact(&mut trailer)?;
    if checksum.as_bytes() != &trailer
        || expected_checksum.is_some_and(|expected| checksum != expected)
    {
        return Err(Error::Integrity("delta bundle checksum mismatch".into()));
    }
    if input.read(&mut [0])? != 0 {
        return Err(Error::Invalid("trailing delta bundle bytes".into()));
    }
    Ok((count, checksum))
}
