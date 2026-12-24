// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Generic typed rebase record framing and pure publication templates.
//!
//! Decoding/shape checks do not prove actual ancestry, immutable model closure,
//! native validity, ownership, fresh guards, authorization or publication. No
//! repository format/writer or adapter semantics are enabled by these records.
use crate::{
    Change, CommitRequest, ContentId, ElementId, Error, ProjectId, RebaseOperationId, Result,
    TransactionId,
    ref_event::{RefOnto, RefState, RefUpdateEvent},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const REBASE_RECORD_PROFILE: u16 = 1;
pub const MAX_SOURCE_REVISIONS: usize = 4096;
pub const MAX_PLAN_BYTES: usize = 256 << 10;
pub const MAX_SMALL_RECORD_BYTES: usize = 16 << 10;
pub const MAX_DECISION_PAYLOAD_BYTES: usize = 16 << 20;
pub const MAX_DECISION_BYTES: usize = MAX_DECISION_PAYLOAD_BYTES + 304;
const STEP_BYTES: usize = 292;
fn invalid(message: &'static str) -> Error {
    Error::Invalid(message.into())
}
fn malformed(message: &'static str) -> Error {
    Error::Integrity(message.into())
}
fn digest(domain: &[u8], chunks: &[&[u8]]) -> ContentId {
    let mut hash = Sha256::new();
    hash.update(domain);
    for chunk in chunks {
        hash.update(chunk);
    }
    ContentId::from_bytes(hash.finalize().into())
}
fn blob(bytes: &[u8]) -> ContentId {
    digest(b"GB\x01\x00", &[bytes])
}
fn allocated(size: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size)
        .map_err(|_| Error::Limit("rebase record allocation"))?;
    Ok(bytes)
}
fn header(bytes: &mut Vec<u8>, magic: &[u8; 4]) {
    bytes.extend(magic);
    bytes.extend(REBASE_RECORD_PROFILE.to_be_bytes());
}
fn name(bytes: &mut Vec<u8>, name: &str) {
    bytes.push(name.len() as u8);
    bytes.extend(name.as_bytes());
}
fn index(index: u32) -> Result<()> {
    if index >= MAX_SOURCE_REVISIONS as u32 {
        Err(invalid("rebase source index exceeds profile"))
    } else {
        Ok(())
    }
}
fn branch_roles(
    source: &str,
    candidate: &str,
    archive: &str,
    workspace: &str,
    onto: Option<&str>,
) -> Result<()> {
    let mut names = [source, candidate, archive, workspace, ""];
    let count = if let Some(onto) = onto {
        names[4] = onto;
        5
    } else {
        4
    };
    for (offset, value) in names[..count].iter().enumerate() {
        crate::draft::branch_name(value)?;
        if names[..offset].contains(value) {
            return Err(invalid("rebase reference roles must be distinct"));
        }
    }
    Ok(())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RebaseMode {
    LinearSource,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebasePlan {
    pub project: ProjectId,
    pub operation: RebaseOperationId,
    pub adapter_profile: u16,
    pub native_codec: u32,
    pub projection: u32,
    pub replay_mode: RebaseMode,
    pub source: String,
    pub original_tip: ContentId,
    pub boundary: ContentId,
    pub onto: RefOnto,
    pub candidate: String,
    pub archive: String,
    pub workspace: String,
    pub sources: Vec<ContentId>,
    pub selected_range_commitment: ContentId,
}
pub(crate) fn validate_sources(
    boundary: ContentId,
    count: usize,
    get: impl Fn(usize) -> ContentId,
) -> Result<()> {
    if count == 0 {
        return Err(invalid("empty rebase source range"));
    }
    if count > MAX_SOURCE_REVISIONS {
        return Err(Error::Limit("rebase source revisions"));
    }
    // Fixed 8-KiB scratch sorts indices, never the caller's ordered sources.
    // This checks uniqueness before allocating owned input and avoids quadratic
    // validation on the maximum 4096-vertex range.
    let mut order = [0u16; MAX_SOURCE_REVISIONS];
    for (current, slot) in order[..count].iter_mut().enumerate() {
        if get(current) == boundary {
            return Err(invalid("rebase boundary is excluded from source range"));
        }
        *slot = u16::try_from(current).expect("bounded source count");
    }
    order[..count].sort_unstable_by_key(|position| get(usize::from(*position)));
    if order[..count]
        .windows(2)
        .any(|pair| get(usize::from(pair[0])) == get(usize::from(pair[1])))
    {
        return Err(invalid("duplicate rebase source revision"));
    }
    Ok(())
}
fn range_from(
    project: ProjectId,
    operation: RebaseOperationId,
    boundary: ContentId,
    count: usize,
    get: impl Fn(usize) -> ContentId,
) -> Result<ContentId> {
    validate_sources(boundary, count, &get)?;
    let mut hash = Sha256::new();
    hash.update(b"bimv/rebase-range/v1\0");
    hash.update(project.as_bytes());
    hash.update(operation.as_bytes());
    hash.update([0]);
    hash.update(boundary.as_bytes());
    hash.update((count as u32).to_be_bytes());
    for current in 0..count {
        hash.update(get(current).as_bytes());
    }
    Ok(ContentId::from_bytes(hash.finalize().into()))
}
/// Exact ordered identity commitment; actual linear parent links are external.
pub fn range_commitment(
    project: ProjectId,
    operation: RebaseOperationId,
    boundary: ContentId,
    sources: &[ContentId],
) -> Result<ContentId> {
    range_from(project, operation, boundary, sources.len(), |index| {
        sources[index]
    })
}
impl RebasePlan {
    pub fn validate(&self) -> Result<()> {
        let onto = match &self.onto {
            RefOnto::ObservedHead { branch, .. } => Some(branch.as_str()),
            RefOnto::PinnedRevision { .. } => None,
        };
        branch_roles(
            &self.source,
            &self.candidate,
            &self.archive,
            &self.workspace,
            onto,
        )?;
        if self.adapter_profile == 0 || self.native_codec == 0 || self.projection == 0 {
            return Err(invalid("rebase codec context must be explicit"));
        }
        if range_commitment(self.project, self.operation, self.boundary, &self.sources)?
            != self.selected_range_commitment
        {
            return Err(invalid("rebase source range commitment mismatch"));
        }
        if self.sources.last() != Some(&self.original_tip) {
            return Err(invalid("rebase range does not end at original tip"));
        }
        Ok(())
    }
    pub fn onto_revision(&self) -> ContentId {
        match self.onto {
            RefOnto::ObservedHead { revision, .. } | RefOnto::PinnedRevision { revision } => {
                revision
            }
        }
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let onto_name = match &self.onto {
            RefOnto::ObservedHead { branch, .. } => 1 + branch.len(),
            _ => 0,
        };
        let size = 6
            + 16
            + 16
            + 2
            + 4
            + 4
            + 1
            + (1 + self.source.len())
            + 64
            + 1
            + 32
            + onto_name
            + (1 + self.candidate.len())
            + (1 + self.archive.len())
            + (1 + self.workspace.len())
            + 4
            + 32 * self.sources.len()
            + 32;
        if size > MAX_PLAN_BYTES {
            return Err(Error::Limit("rebase plan bytes"));
        }
        let mut bytes = allocated(size)?;
        header(&mut bytes, b"GBRP");
        bytes.extend(self.project.as_bytes());
        bytes.extend(self.operation.as_bytes());
        bytes.extend(self.adapter_profile.to_be_bytes());
        bytes.extend(self.native_codec.to_be_bytes());
        bytes.extend(self.projection.to_be_bytes());
        bytes.push(0);
        name(&mut bytes, &self.source);
        bytes.extend(self.original_tip.as_bytes());
        bytes.extend(self.boundary.as_bytes());
        put_onto(&mut bytes, &self.onto);
        name(&mut bytes, &self.candidate);
        name(&mut bytes, &self.archive);
        name(&mut bytes, &self.workspace);
        bytes.extend((self.sources.len() as u32).to_be_bytes());
        for source in &self.sources {
            bytes.extend(source.as_bytes());
        }
        bytes.extend(self.selected_range_commitment.as_bytes());
        Ok(bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        Self::decode_with_limits(bytes, MAX_SOURCE_REVISIONS, MAX_PLAN_BYTES)
    }
    /// Counts, framing, range integrity and roles are checked before copying any
    /// input-derived source vector/name. Bounds cannot widen this profile.
    pub fn decode_with_limits(bytes: &[u8], max_sources: usize, max_bytes: usize) -> Result<Self> {
        if max_sources > MAX_SOURCE_REVISIONS || max_bytes > MAX_PLAN_BYTES {
            return Err(invalid("rebase decoder limits exceed profile"));
        }
        let mut reader = Reader::new(bytes, b"GBRP", max_bytes)?;
        let project = ProjectId::from_bytes(reader.array()?);
        let operation = RebaseOperationId::from_bytes(reader.array()?);
        let adapter_profile = reader.u16()?;
        let native_codec = reader.u32()?;
        let projection = reader.u32()?;
        if adapter_profile == 0 || native_codec == 0 || projection == 0 {
            return Err(malformed("invalid rebase codec context"));
        }
        if reader.byte()? != 0 {
            return Err(malformed("unsupported rebase replay mode"));
        }
        let source = reader.name()?;
        let original_tip = reader.cid()?;
        let boundary = reader.cid()?;
        let onto = reader.onto()?;
        let candidate = reader.name()?;
        let archive = reader.name()?;
        let workspace = reader.name()?;
        let count = usize::try_from(reader.u32()?)
            .map_err(|_| Error::Limit("rebase source count address space"))?;
        if count > max_sources {
            return Err(Error::Limit("rebase source revisions"));
        }
        let source_bytes = reader.take(
            count
                .checked_mul(32)
                .ok_or(Error::Limit("rebase source bytes"))?,
        )?;
        let sources = source_bytes.as_chunks::<32>().0;
        let selected_range_commitment = reader.cid()?;
        reader.finish()?;
        branch_roles(source, candidate, archive, workspace, onto.branch())
            .map_err(|_| malformed("invalid rebase branch roles"))?;
        let expected = range_from(project, operation, boundary, count, |index| {
            ContentId::from_bytes(sources[index])
        })?;
        if expected != selected_range_commitment
            || sources.last().map(|value| ContentId::from_bytes(*value)) != Some(original_tip)
        {
            return Err(malformed("invalid rebase selected range"));
        }
        let sources = owned_sources(sources)?;
        Ok(Self {
            project,
            operation,
            adapter_profile,
            native_codec,
            projection,
            replay_mode: RebaseMode::LinearSource,
            source: source.into(),
            original_tip,
            boundary,
            onto: onto.owned(),
            candidate: candidate.into(),
            archive: archive.into(),
            workspace: workspace.into(),
            sources,
            selected_range_commitment,
        })
    }
    pub fn id(&self) -> Result<ContentId> {
        Ok(digest(
            b"bimv/rebase-plan/v1\0",
            &[&self.canonical_bytes()?],
        ))
    }
    pub fn blob_id(&self) -> Result<ContentId> {
        Ok(blob(&self.canonical_bytes()?))
    }
}
fn owned_sources(sources: &[[u8; 32]]) -> Result<Vec<ContentId>> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(sources.len())
        .map_err(|_| Error::Limit("rebase sources allocation"))?;
    result.extend(sources.iter().map(|source| ContentId::from_bytes(*source)));
    Ok(result)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "phase",
    content = "details",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum RebasePhase {
    Active,
    Ready,
    Published {
        event_transaction: TransactionId,
        event_id: ContentId,
        source_old_tip: ContentId,
        source_new_tip: ContentId,
    },
    Cancelled {
        reason: u8,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebaseState {
    pub project: ProjectId,
    pub operation: RebaseOperationId,
    pub plan: ContentId,
    pub selected_range_commitment: ContentId,
    pub next_index: u32,
    pub mapped_tip: ContentId,
    pub mapping_digest: ContentId,
    pub phase: RebasePhase,
}
impl RebaseState {
    pub fn validate(&self) -> Result<()> {
        if self.next_index > MAX_SOURCE_REVISIONS as u32 {
            return Err(Error::Limit("rebase state index"));
        }
        match self.phase {
            RebasePhase::Active if self.next_index >= MAX_SOURCE_REVISIONS as u32 => {
                return Err(invalid("active rebase state has no remaining source slot"));
            }
            RebasePhase::Ready | RebasePhase::Published { .. } if self.next_index == 0 => {
                return Err(invalid("ready rebase state cannot precede every mapping"));
            }
            RebasePhase::Published { source_new_tip, .. } if source_new_tip != self.mapped_tip => {
                return Err(invalid("published rebase tip disagrees with mapping"));
            }
            RebasePhase::Cancelled { reason } if reason != 0 => {
                return Err(invalid("unsupported rebase cancellation reason"));
            }
            _ => {}
        }
        Ok(())
    }
    pub fn validate_for(&self, plan: &RebasePlan) -> Result<()> {
        self.validate()?;
        plan.validate()?;
        if self.project != plan.project
            || self.operation != plan.operation
            || self.plan != plan.id()?
            || self.selected_range_commitment != plan.selected_range_commitment
        {
            return Err(invalid("rebase state plan context mismatch"));
        }
        let count = plan.sources.len();
        if self.next_index as usize > count {
            return Err(invalid("rebase state exceeds selected range"));
        }
        match self.phase {
            RebasePhase::Active if self.next_index as usize >= count => {
                return Err(invalid("completed rebase mapping must be ready"));
            }
            RebasePhase::Ready | RebasePhase::Published { .. }
                if self.next_index as usize != count =>
            {
                return Err(invalid("ready rebase state is missing mappings"));
            }
            RebasePhase::Published { source_old_tip, .. }
                if source_old_tip != plan.original_tip =>
            {
                return Err(invalid("published original tip differs from plan"));
            }
            _ => {}
        }
        if self.next_index == 0
            && (self.mapped_tip != plan.onto_revision()
                || self.mapping_digest != empty_mapping_digest(self.plan))
        {
            return Err(invalid("initial rebase mapping context mismatch"));
        }
        Ok(())
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut bytes = allocated(283)?;
        header(&mut bytes, b"GBRS");
        put_context(&mut bytes, self.project, self.operation, self.plan);
        bytes.extend(self.selected_range_commitment.as_bytes());
        bytes.extend(self.next_index.to_be_bytes());
        bytes.extend(self.mapped_tip.as_bytes());
        bytes.extend(self.mapping_digest.as_bytes());
        match self.phase {
            RebasePhase::Active => bytes.push(0),
            RebasePhase::Ready => bytes.push(1),
            RebasePhase::Published {
                event_transaction,
                event_id,
                source_old_tip,
                source_new_tip,
            } => {
                bytes.push(2);
                bytes.extend(event_transaction.as_bytes());
                bytes.extend(event_id.as_bytes());
                bytes.extend(source_old_tip.as_bytes());
                bytes.extend(source_new_tip.as_bytes());
            }
            RebasePhase::Cancelled { reason } => {
                bytes.push(3);
                bytes.push(reason);
            }
        }
        Ok(bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes, b"GBRS", MAX_SMALL_RECORD_BYTES)?;
        let (project, operation, plan) = reader.context()?;
        let selected_range_commitment = reader.cid()?;
        let next_index = reader.u32()?;
        let mapped_tip = reader.cid()?;
        let mapping_digest = reader.cid()?;
        let phase = match reader.byte()? {
            0 => RebasePhase::Active,
            1 => RebasePhase::Ready,
            2 => RebasePhase::Published {
                event_transaction: reader.tx()?,
                event_id: reader.cid()?,
                source_old_tip: reader.cid()?,
                source_new_tip: reader.cid()?,
            },
            3 => RebasePhase::Cancelled {
                reason: reader.byte()?,
            },
            _ => return Err(malformed("unsupported rebase phase")),
        };
        reader.finish()?;
        let state = Self {
            project,
            operation,
            plan,
            selected_range_commitment,
            next_index,
            mapped_tip,
            mapping_digest,
            phase,
        };
        state.validate()?;
        Ok(state)
    }
    pub fn blob_id(&self) -> Result<ContentId> {
        Ok(blob(&self.canonical_bytes()?))
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebaseStepContext {
    pub project: ProjectId,
    pub operation: RebaseOperationId,
    pub plan: ContentId,
    pub selected_range_commitment: ContentId,
    pub index: u32,
    pub original: ContentId,
    pub original_parent: ContentId,
    pub mapped_parent: ContentId,
    pub workspace_predecessor: ContentId,
    pub old_delta_commitment: ContentId,
    pub adapter_context_commitment: ContentId,
}
impl RebaseStepContext {
    pub fn validate(&self) -> Result<()> {
        index(self.index)?;
        if self.original == self.original_parent {
            return Err(invalid("rebase original cannot be its own parent"));
        }
        Ok(())
    }
    pub fn validate_for(
        &self,
        plan: &RebasePlan,
        state: &RebaseState,
        workspace_predecessor: ContentId,
    ) -> Result<()> {
        self.validate()?;
        state.validate_for(plan)?;
        if !matches!(state.phase, RebasePhase::Active)
            || self.project != plan.project
            || self.operation != plan.operation
            || self.plan != state.plan
            || self.selected_range_commitment != plan.selected_range_commitment
            || self.index != state.next_index
            || self.mapped_parent != state.mapped_tip
            || self.workspace_predecessor != workspace_predecessor
        {
            return Err(invalid("rebase step state context mismatch"));
        }
        source_context(plan, self.index, self.original, self.original_parent)
    }
    fn put(&self, bytes: &mut Vec<u8>) {
        put_context(bytes, self.project, self.operation, self.plan);
        bytes.extend(self.selected_range_commitment.as_bytes());
        bytes.extend(self.index.to_be_bytes());
        for id in [
            self.original,
            self.original_parent,
            self.mapped_parent,
            self.workspace_predecessor,
            self.old_delta_commitment,
            self.adapter_context_commitment,
        ] {
            bytes.extend(id.as_bytes());
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebaseDecision {
    pub context: RebaseStepContext,
    pub decision_profile: u16,
    pub payload: Vec<u8>,
}
impl RebaseDecision {
    pub fn validate(&self) -> Result<()> {
        self.context.validate()?;
        if self.decision_profile == 0 {
            return Err(invalid("decision payload profile must be explicit"));
        }
        if self.payload.len() > MAX_DECISION_PAYLOAD_BYTES {
            return Err(Error::Limit("rebase decision payload"));
        }
        Ok(())
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut bytes = allocated(6 + STEP_BYTES + 2 + 4 + self.payload.len())?;
        header(&mut bytes, b"GBRD");
        self.context.put(&mut bytes);
        bytes.extend(self.decision_profile.to_be_bytes());
        bytes.extend((self.payload.len() as u32).to_be_bytes());
        bytes.extend(&self.payload);
        Ok(bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        Self::decode_with_payload_limit(bytes, MAX_DECISION_PAYLOAD_BYTES)
    }
    pub fn decode_with_payload_limit(bytes: &[u8], max_payload_bytes: usize) -> Result<Self> {
        if max_payload_bytes > MAX_DECISION_PAYLOAD_BYTES {
            return Err(invalid("decision decoder limit exceeds profile"));
        }
        let mut reader = Reader::new(bytes, b"GBRD", MAX_DECISION_BYTES)?;
        let context = reader.step()?;
        let decision_profile = reader.u16()?;
        if decision_profile == 0 {
            return Err(malformed("invalid decision payload profile"));
        }
        let count = usize::try_from(reader.u32()?)
            .map_err(|_| Error::Limit("decision payload address space"))?;
        if count > max_payload_bytes {
            return Err(Error::Limit("rebase decision payload"));
        }
        let raw = reader.take(count)?;
        reader.finish()?;
        context.validate()?;
        let mut payload = allocated(count)?;
        payload.extend(raw);
        Ok(Self {
            context,
            decision_profile,
            payload,
        })
    }
    pub fn blob_id(&self) -> Result<ContentId> {
        Ok(blob(&self.canonical_bytes()?))
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    EmptyResolvedDelta,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "outcome",
    content = "details",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum MappingOutcome {
    Applied {
        result_revision: ContentId,
        model_transaction: TransactionId,
        request_commitment: ContentId,
    },
    Skipped {
        equivalent_revision: ContentId,
        reason: SkipReason,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebaseMapping {
    pub project: ProjectId,
    pub operation: RebaseOperationId,
    pub plan: ContentId,
    pub index: u32,
    pub original: ContentId,
    pub original_parent: ContentId,
    pub mapped_parent: ContentId,
    pub decision_blob_id: ContentId,
    pub old_delta_commitment: ContentId,
    pub outcome: MappingOutcome,
}
fn source_context(
    plan: &RebasePlan,
    position: u32,
    original: ContentId,
    parent: ContentId,
) -> Result<()> {
    let position = position as usize;
    if plan.sources.get(position) != Some(&original)
        || parent
            != if position == 0 {
                plan.boundary
            } else {
                *plan
                    .sources
                    .get(position - 1)
                    .ok_or_else(|| invalid("missing rebase predecessor"))?
            }
    {
        return Err(invalid("rebase mapping original range mismatch"));
    }
    Ok(())
}
impl RebaseMapping {
    pub fn validate(&self) -> Result<()> {
        index(self.index)?;
        if self.original == self.original_parent {
            return Err(invalid("rebase original cannot be its own parent"));
        }
        match self.outcome {
            MappingOutcome::Applied {
                result_revision, ..
            } if result_revision == self.mapped_parent || result_revision == self.original => {
                return Err(invalid("applied mapping requires a new revision"));
            }
            MappingOutcome::Skipped {
                equivalent_revision,
                ..
            } if equivalent_revision != self.mapped_parent => {
                return Err(invalid("skipped mapping must preserve mapped parent"));
            }
            _ => {}
        }
        Ok(())
    }
    pub fn validate_for(&self, plan: &RebasePlan) -> Result<()> {
        self.validate()?;
        plan.validate()?;
        if self.project != plan.project
            || self.operation != plan.operation
            || self.plan != plan.id()?
        {
            return Err(invalid("rebase mapping plan context mismatch"));
        }
        source_context(plan, self.index, self.original, self.original_parent)
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut bytes = allocated(315)?;
        header(&mut bytes, b"GBRM");
        put_context(&mut bytes, self.project, self.operation, self.plan);
        bytes.extend(self.index.to_be_bytes());
        for id in [
            self.original,
            self.original_parent,
            self.mapped_parent,
            self.decision_blob_id,
            self.old_delta_commitment,
        ] {
            bytes.extend(id.as_bytes());
        }
        match self.outcome {
            MappingOutcome::Applied {
                result_revision,
                model_transaction,
                request_commitment,
            } => {
                bytes.push(0);
                bytes.extend(result_revision.as_bytes());
                bytes.extend(model_transaction.as_bytes());
                bytes.extend(request_commitment.as_bytes());
            }
            MappingOutcome::Skipped {
                equivalent_revision,
                reason: SkipReason::EmptyResolvedDelta,
            } => {
                bytes.push(1);
                bytes.extend(equivalent_revision.as_bytes());
                bytes.push(0);
            }
        }
        Ok(bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes, b"GBRM", MAX_SMALL_RECORD_BYTES)?;
        let (project, operation, plan) = reader.context()?;
        let index = reader.u32()?;
        let original = reader.cid()?;
        let original_parent = reader.cid()?;
        let mapped_parent = reader.cid()?;
        let decision_blob_id = reader.cid()?;
        let old_delta_commitment = reader.cid()?;
        let outcome = match reader.byte()? {
            0 => MappingOutcome::Applied {
                result_revision: reader.cid()?,
                model_transaction: reader.tx()?,
                request_commitment: reader.cid()?,
            },
            1 => {
                let equivalent_revision = reader.cid()?;
                if reader.byte()? != 0 {
                    return Err(malformed("unsupported rebase skip reason"));
                }
                MappingOutcome::Skipped {
                    equivalent_revision,
                    reason: SkipReason::EmptyResolvedDelta,
                }
            }
            _ => return Err(malformed("unsupported rebase mapping outcome")),
        };
        reader.finish()?;
        let mapping = Self {
            project,
            operation,
            plan,
            index,
            original,
            original_parent,
            mapped_parent,
            decision_blob_id,
            old_delta_commitment,
            outcome,
        };
        mapping.validate()?;
        Ok(mapping)
    }
    pub fn blob_id(&self) -> Result<ContentId> {
        Ok(blob(&self.canonical_bytes()?))
    }
    /// Deterministic record-state transition only. The caller must separately
    /// prove decision/native/source/result closure and atomic publication.
    pub fn next_state(&self, plan: &RebasePlan, state: &RebaseState) -> Result<RebaseState> {
        self.validate_for(plan)?;
        state.validate_for(plan)?;
        if !matches!(state.phase, RebasePhase::Active)
            || state.next_index != self.index
            || state.mapped_tip != self.mapped_parent
        {
            return Err(invalid("rebase mapping does not advance this state"));
        }
        let next_index = self.index + 1;
        let mapped_tip = match self.outcome {
            MappingOutcome::Applied {
                result_revision, ..
            } => result_revision,
            MappingOutcome::Skipped {
                equivalent_revision,
                ..
            } => equivalent_revision,
        };
        let next = RebaseState {
            project: state.project,
            operation: state.operation,
            plan: state.plan,
            selected_range_commitment: state.selected_range_commitment,
            next_index,
            mapped_tip,
            mapping_digest: mapping_link_digest(state.mapping_digest, self.index, self.blob_id()?)?,
            phase: if next_index as usize == plan.sources.len() {
                RebasePhase::Ready
            } else {
                RebasePhase::Active
            },
        };
        next.validate_for(plan)?;
        Ok(next)
    }
}
pub fn empty_mapping_digest(plan: ContentId) -> ContentId {
    digest(b"bimv/rebase-mapping-chain/v1\0", &[plan.as_bytes()])
}
pub fn mapping_link_digest(
    previous: ContentId,
    position: u32,
    mapping_blob_id: ContentId,
) -> Result<ContentId> {
    index(position)?;
    Ok(digest(
        b"bimv/rebase-mapping-link/v1\0",
        &[
            previous.as_bytes(),
            &position.to_be_bytes(),
            mapping_blob_id.as_bytes(),
        ],
    ))
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RebasePublication {
    pub project: ProjectId,
    pub operation: RebaseOperationId,
    pub plan: ContentId,
    pub selected_range_commitment: ContentId,
    pub plan_checkpoint: ContentId,
    pub mapping_checkpoint: ContentId,
    pub event_transaction: TransactionId,
    pub event_id: ContentId,
    pub source_old_tip: ContentId,
    pub source_new_tip: ContentId,
    pub archive: String,
    pub archive_head: ContentId,
}
impl RebasePublication {
    pub fn validate(&self) -> Result<()> {
        crate::draft::branch_name(&self.archive)?;
        if self.archive_head != self.source_old_tip {
            return Err(invalid("rebase publication loses archived original tip"));
        }
        Ok(())
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut bytes = allocated(6 + 32 + 128 + 16 + 96 + 1 + self.archive.len() + 32)?;
        header(&mut bytes, b"GBRF");
        put_context(&mut bytes, self.project, self.operation, self.plan);
        for id in [
            self.selected_range_commitment,
            self.plan_checkpoint,
            self.mapping_checkpoint,
        ] {
            bytes.extend(id.as_bytes());
        }
        bytes.extend(self.event_transaction.as_bytes());
        for id in [self.event_id, self.source_old_tip, self.source_new_tip] {
            bytes.extend(id.as_bytes());
        }
        name(&mut bytes, &self.archive);
        bytes.extend(self.archive_head.as_bytes());
        Ok(bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes, b"GBRF", MAX_SMALL_RECORD_BYTES)?;
        let (project, operation, plan) = reader.context()?;
        let selected_range_commitment = reader.cid()?;
        let plan_checkpoint = reader.cid()?;
        let mapping_checkpoint = reader.cid()?;
        let event_transaction = reader.tx()?;
        let event_id = reader.cid()?;
        let source_old_tip = reader.cid()?;
        let source_new_tip = reader.cid()?;
        let archive = reader.name()?;
        let archive_head = reader.cid()?;
        reader.finish()?;
        if archive_head != source_old_tip {
            return Err(malformed("invalid rebase publication archive"));
        }
        Ok(Self {
            project,
            operation,
            plan,
            selected_range_commitment,
            plan_checkpoint,
            mapping_checkpoint,
            event_transaction,
            event_id,
            source_old_tip,
            source_new_tip,
            archive: archive.into(),
            archive_head,
        })
    }
    pub fn blob_id(&self) -> Result<ContentId> {
        Ok(blob(&self.canonical_bytes()?))
    }
}
/// Pure exact STATE+PUBLICATION template. Supplied checkpoints are bindings, not
/// proofs of actual tree contents/ancestry/ownership; native verification and
/// current guard checks remain required. No model revision is manufactured.
pub fn publication_completion_request(
    plan: &RebasePlan,
    genesis_checkpoint: ContentId,
    ready: &RebaseState,
    ready_checkpoint: ContentId,
    event: &RefUpdateEvent,
) -> Result<CommitRequest> {
    plan.validate()?;
    ready.validate_for(plan)?;
    event.request.validate()?;
    if !matches!(ready.phase, RebasePhase::Ready) {
        return Err(invalid("publication requires a complete ready mapping"));
    }
    let request = &event.request;
    if request.project != plan.project
        || request.operation != plan.operation
        || request.plan_checkpoint != genesis_checkpoint
        || request.ownership_checkpoint != genesis_checkpoint
        || request.mapping_checkpoint != ready_checkpoint
        || request.selected_range_commitment != plan.selected_range_commitment
        || request.source != plan.source
        || request.archive != plan.archive
        || request.candidate != plan.candidate
        || request.workspace != plan.workspace
        || request.onto != plan.onto
        || request.expected_source != RefState::Present(plan.original_tip)
        || request.replacement_source != RefState::Present(ready.mapped_tip)
    {
        return Err(invalid(
            "reference event does not publish this rebase plan/mapping",
        ));
    }
    let event_id = event.id()?;
    let mut published = ready.clone();
    published.phase = RebasePhase::Published {
        event_transaction: request.transaction,
        event_id,
        source_old_tip: plan.original_tip,
        source_new_tip: ready.mapped_tip,
    };
    let publication = RebasePublication {
        project: plan.project,
        operation: plan.operation,
        plan: ready.plan,
        selected_range_commitment: plan.selected_range_commitment,
        plan_checkpoint: genesis_checkpoint,
        mapping_checkpoint: ready_checkpoint,
        event_transaction: request.transaction,
        event_id,
        source_old_tip: plan.original_tip,
        source_new_tip: ready.mapped_tip,
        archive: plan.archive.clone(),
        archive_head: plan.original_tip,
    };
    let mut changes = vec![
        Change {
            element: state_key(),
            expected: Some(ready.blob_id()?),
            value: Some(published.canonical_bytes()?),
        },
        Change {
            element: publication_key(),
            expected: None,
            value: Some(publication.canonical_bytes()?),
        },
    ];
    if changes[0].element == changes[1].element {
        return Err(Error::Integrity(
            "rebase publication record key collision".into(),
        ));
    }
    changes.sort_unstable_by_key(|change| change.element);
    Ok(CommitRequest {
        branch: request.workspace.clone(),
        transaction: request.completion_transaction,
        expected_head: Some(ready_checkpoint),
        changes,
        message: request.completion_message.clone(),
    })
}
fn key(label: &[u8], suffix: &[u8]) -> ElementId {
    let value = digest(b"bimv/rebase-record-key/v1\0", &[label, suffix]);
    ElementId::from_bytes(value.as_bytes()[..16].try_into().expect("fixed digest"))
}
pub fn plan_key() -> ElementId {
    key(b"plan", &[])
}
pub fn state_key() -> ElementId {
    key(b"state", &[])
}
pub fn publication_key() -> ElementId {
    key(b"publication", &[])
}
pub fn mapping_key(position: u32) -> Result<ElementId> {
    index(position)?;
    Ok(key(b"mapping", &position.to_be_bytes()))
}
pub fn decision_key(position: u32) -> Result<ElementId> {
    index(position)?;
    Ok(key(b"decision", &position.to_be_bytes()))
}
/// Complete sorted key universe. Writers must refuse any truncated-key collision.
pub fn workspace_keys(source_count: usize) -> Result<Vec<ElementId>> {
    if source_count == 0 || source_count > MAX_SOURCE_REVISIONS {
        return Err(invalid("invalid workspace source count"));
    }
    let mut keys = Vec::new();
    keys.try_reserve_exact(3 + 2 * source_count)
        .map_err(|_| Error::Limit("rebase workspace key allocation"))?;
    keys.extend([plan_key(), state_key(), publication_key()]);
    for position in 0..source_count {
        keys.push(mapping_key(position as u32)?);
        keys.push(decision_key(position as u32)?);
    }
    keys.sort_unstable();
    if keys.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(Error::Integrity(
            "rebase workspace record key collision".into(),
        ));
    }
    Ok(keys)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalDeltaEntry {
    pub element: ElementId,
    pub old: Option<ContentId>,
    pub new: Option<ContentId>,
}
/// Complete actual comparison is external. This hashes a bounded strictly
/// ordered supplied delta without allocating an encoded copy. Absent differs
/// from a present empty-value core BLOB identity; no-op entries are rejected.
pub fn original_delta_commitment(
    project: ProjectId,
    original_parent: ContentId,
    original: ContentId,
    changes: &[OriginalDeltaEntry],
    max_changes: usize,
) -> Result<ContentId> {
    if changes.len() > max_changes || u32::try_from(changes.len()).is_err() {
        return Err(Error::Limit("original delta changes"));
    }
    if original == original_parent {
        return Err(invalid("original revision cannot be its own parent"));
    }
    for (position, change) in changes.iter().enumerate() {
        if change.old == change.new {
            return Err(invalid("original delta contains unchanged entry"));
        }
        if position != 0 && changes[position - 1].element >= change.element {
            return Err(invalid("original delta entries must be unique and ordered"));
        }
    }
    let mut hash = Sha256::new();
    hash.update(b"bimv/rebase-original-delta/v1\0");
    hash.update(project.as_bytes());
    hash.update(original_parent.as_bytes());
    hash.update(original.as_bytes());
    hash.update((changes.len() as u32).to_be_bytes());
    for change in changes {
        hash.update(change.element.as_bytes());
        for value in [change.old, change.new] {
            match value {
                None => hash.update([0]),
                Some(value) => {
                    hash.update([1]);
                    hash.update(value.as_bytes());
                }
            }
        }
    }
    Ok(ContentId::from_bytes(hash.finalize().into()))
}
fn put_context(
    bytes: &mut Vec<u8>,
    project: ProjectId,
    operation: RebaseOperationId,
    plan: ContentId,
) {
    bytes.extend(project.as_bytes());
    bytes.extend(operation.as_bytes());
    bytes.extend(plan.as_bytes());
}
fn put_onto(bytes: &mut Vec<u8>, onto: &RefOnto) {
    match onto {
        RefOnto::ObservedHead { branch, revision } => {
            bytes.push(0);
            bytes.extend(revision.as_bytes());
            name(bytes, branch);
        }
        RefOnto::PinnedRevision { revision } => {
            bytes.push(1);
            bytes.extend(revision.as_bytes());
        }
    }
}
#[derive(Clone, Copy)]
enum BorrowedOnto<'a> {
    Observed {
        branch: &'a str,
        revision: ContentId,
    },
    Pinned {
        revision: ContentId,
    },
}
impl BorrowedOnto<'_> {
    fn branch(&self) -> Option<&str> {
        match self {
            Self::Observed { branch, .. } => Some(branch),
            _ => None,
        }
    }
    fn owned(self) -> RefOnto {
        match self {
            Self::Observed { branch, revision } => RefOnto::ObservedHead {
                branch: branch.into(),
                revision,
            },
            Self::Pinned { revision } => RefOnto::PinnedRevision { revision },
        }
    }
}
struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8], magic: &[u8; 4], max: usize) -> Result<Self> {
        if bytes.len() > max {
            return Err(Error::Limit("rebase record bytes"));
        }
        let mut reader = Self { bytes, offset: 0 };
        if reader.take(4)? != magic || reader.u16()? != REBASE_RECORD_PROFILE {
            return Err(malformed("unsupported rebase record profile"));
        }
        Ok(reader)
    }
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(count)
            .ok_or_else(|| malformed("rebase field length overflow"))?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or_else(|| malformed("truncated rebase record"))?;
        self.offset = end;
        Ok(value)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("checked length"))
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.array()?))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }
    fn cid(&mut self) -> Result<ContentId> {
        Ok(ContentId::from_bytes(self.array()?))
    }
    fn tx(&mut self) -> Result<TransactionId> {
        Ok(TransactionId::from_bytes(self.array()?))
    }
    fn name(&mut self) -> Result<&'a str> {
        let count = usize::from(self.byte()?);
        if count == 0 || count > 128 {
            return Err(malformed("invalid rebase branch width"));
        }
        let value = std::str::from_utf8(self.take(count)?)
            .map_err(|_| malformed("invalid rebase branch UTF-8"))?;
        crate::draft::branch_name(value).map_err(|_| malformed("invalid rebase branch name"))?;
        Ok(value)
    }
    fn onto(&mut self) -> Result<BorrowedOnto<'a>> {
        let mode = self.byte()?;
        let revision = self.cid()?;
        match mode {
            0 => Ok(BorrowedOnto::Observed {
                branch: self.name()?,
                revision,
            }),
            1 => Ok(BorrowedOnto::Pinned { revision }),
            _ => Err(malformed("unsupported rebase onto mode")),
        }
    }
    fn context(&mut self) -> Result<(ProjectId, RebaseOperationId, ContentId)> {
        Ok((
            ProjectId::from_bytes(self.array()?),
            RebaseOperationId::from_bytes(self.array()?),
            self.cid()?,
        ))
    }
    fn step(&mut self) -> Result<RebaseStepContext> {
        let (project, operation, plan) = self.context()?;
        Ok(RebaseStepContext {
            project,
            operation,
            plan,
            selected_range_commitment: self.cid()?,
            index: self.u32()?,
            original: self.cid()?,
            original_parent: self.cid()?,
            mapped_parent: self.cid()?,
            workspace_predecessor: self.cid()?,
            old_delta_commitment: self.cid()?,
            adapter_context_commitment: self.cid()?,
        })
    }
    fn finish(self) -> Result<()> {
        if self.offset != self.bytes.len() {
            return Err(malformed("trailing rebase record bytes"));
        }
        Ok(())
    }
}
