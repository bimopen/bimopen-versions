// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Purpose-specific portable controlled reference-publication framing.
//!
//! Canonical framing and required guards do not prove native ownership, mapping
//! closure, authorization, freshness or atomic publication. No native format or
//! reference writer is enabled by this module. Typed rebase/start/mapping and
//! completion verification remain required before any operation is applied.
use crate::{ContentId, Error, ProjectId, Result, TransactionId, id::RebaseOperationId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const REF_UPDATE_PROFILE: u16 = 1;
pub const MAX_REF_GUARDS: usize = 32;
pub const MAX_REF_UPDATE_REQUEST_BYTES: usize = 10_258;
pub const MAX_REF_UPDATE_EVENT_BYTES: usize = 10_268;
const MAX_MESSAGE_BYTES: usize = 4096;
const PURPOSE_REBASE_PUBLISH: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "state",
    content = "revision",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum RefState {
    Absent,
    PresentEmpty,
    Present(ContentId),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefGuard {
    pub branch: String,
    pub state: RefState,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum RefOnto {
    ObservedHead { branch: String, revision: ContentId },
    PinnedRevision { revision: ContentId },
}
/// Input, not a validation certificate. Public construction/deserialization must
/// pass validate/canonical_bytes; those checks still establish shape only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefUpdateRequest {
    pub project: ProjectId,
    pub transaction: TransactionId,
    pub operation: RebaseOperationId,
    pub source: String,
    pub expected_source: RefState,
    pub replacement_source: RefState,
    pub plan_checkpoint: ContentId,
    pub mapping_checkpoint: ContentId,
    pub ownership_checkpoint: ContentId,
    pub selected_range_commitment: ContentId,
    pub archive: String,
    pub archive_head: ContentId,
    pub onto: RefOnto,
    pub candidate: String,
    pub workspace: String,
    pub completion_transaction: TransactionId,
    pub completion_message: String,
    pub read_guards: Vec<RefGuard>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefUpdateEvent {
    pub request: RefUpdateRequest,
}
pub const MAX_RETAINED_REF_EVENT_ROWS: u16 = 64;

/// Immutable metadata for an event retained in a local replica. The source
/// states describe the historical operation rather than any current branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedRefEvent {
    pub transaction: TransactionId,
    pub event: ContentId,
    pub source: String,
    pub expected_source: RefState,
    pub replacement_source: RefState,
}

#[derive(Clone, Copy)]
struct Guard<'a> {
    branch: &'a str,
    state: RefState,
}
#[derive(Clone, Copy)]
enum Onto<'a> {
    Observed {
        branch: &'a str,
        revision: ContentId,
    },
    Pinned {
        revision: ContentId,
    },
}
impl<'a> From<&'a RefOnto> for Onto<'a> {
    fn from(onto: &'a RefOnto) -> Self {
        match onto {
            RefOnto::ObservedHead { branch, revision } => Self::Observed {
                branch,
                revision: *revision,
            },
            RefOnto::PinnedRevision { revision } => Self::Pinned {
                revision: *revision,
            },
        }
    }
}
struct Shape<'a> {
    source: &'a str,
    expected: RefState,
    replacement: RefState,
    transaction: TransactionId,
    completion: TransactionId,
    mapping: ContentId,
    archive: &'a str,
    archive_head: ContentId,
    onto: Onto<'a>,
    candidate: &'a str,
    workspace: &'a str,
    message: &'a str,
    guards: &'a [Guard<'a>],
}
fn invalid(message: &'static str) -> Error {
    Error::Invalid(message.into())
}
fn malformed(message: &'static str) -> Error {
    Error::Integrity(message.into())
}
fn check_shape(shape: &Shape<'_>) -> Result<()> {
    if shape.guards.len() > MAX_REF_GUARDS {
        return Err(Error::Limit("reference guards"));
    }
    if shape.message.len() > MAX_MESSAGE_BYTES {
        return Err(Error::Limit("reference completion message"));
    }
    if shape.transaction == shape.completion {
        return Err(invalid(
            "reference event and completion transactions must differ",
        ));
    }
    let RefState::Present(old) = shape.expected else {
        return Err(invalid(
            "rebase publication requires an existing source revision",
        ));
    };
    let RefState::Present(new) = shape.replacement else {
        return Err(invalid(
            "rebase publication requires a replacement revision",
        ));
    };
    if old != shape.archive_head {
        return Err(invalid(
            "archived reference must retain the expected source tip",
        ));
    }
    let mut names = [
        shape.source,
        shape.archive,
        shape.candidate,
        shape.workspace,
        "",
    ];
    let count = match shape.onto {
        Onto::Observed { branch, .. } => {
            names[4] = branch;
            5
        }
        Onto::Pinned { .. } => 4,
    };
    for (index, name) in names[..count].iter().enumerate() {
        crate::draft::branch_name(name)?;
        if names[..index].contains(name) {
            return Err(invalid("reference roles must have distinct names"));
        }
    }
    for (index, guard) in shape.guards.iter().enumerate() {
        crate::draft::branch_name(guard.branch)?;
        if guard.branch == shape.source {
            return Err(invalid(
                "source precondition must not be repeated as a guard",
            ));
        }
        if index != 0 && shape.guards[index - 1].branch >= guard.branch {
            return Err(invalid(
                "reference guards must be unique and strictly ordered",
            ));
        }
    }
    let required = |branch: &str, head: ContentId| -> Result<()> {
        let guard = shape
            .guards
            .binary_search_by(|guard| guard.branch.cmp(branch))
            .ok()
            .map(|index| shape.guards[index].state);
        if guard != Some(RefState::Present(head)) {
            return Err(invalid("missing or contradictory required reference guard"));
        }
        Ok(())
    };
    required(shape.archive, old)?;
    required(shape.candidate, new)?;
    required(shape.workspace, shape.mapping)?;
    if let Onto::Observed { branch, revision } = shape.onto {
        required(branch, revision)?;
    }
    Ok(())
}
fn empty_guards<'a>() -> [Guard<'a>; MAX_REF_GUARDS] {
    [Guard {
        branch: "",
        state: RefState::Absent,
    }; MAX_REF_GUARDS]
}
impl RefUpdateRequest {
    fn shape<'a>(&'a self, guards: &'a [Guard<'a>]) -> Shape<'a> {
        Shape {
            source: &self.source,
            expected: self.expected_source,
            replacement: self.replacement_source,
            transaction: self.transaction,
            completion: self.completion_transaction,
            mapping: self.mapping_checkpoint,
            archive: &self.archive,
            archive_head: self.archive_head,
            onto: (&self.onto).into(),
            candidate: &self.candidate,
            workspace: &self.workspace,
            message: &self.completion_message,
            guards,
        }
    }
    /// Bounded structural checks only; immutable native/typed closure is external.
    pub fn validate(&self) -> Result<()> {
        if self.read_guards.len() > MAX_REF_GUARDS {
            return Err(Error::Limit("reference guards"));
        }
        let mut guards = empty_guards();
        for (slot, value) in guards.iter_mut().zip(&self.read_guards) {
            *slot = Guard {
                branch: &value.branch,
                state: value.state,
            };
        }
        check_shape(&self.shape(&guards[..self.read_guards.len()]))
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(MAX_REF_UPDATE_REQUEST_BYTES)
            .map_err(|_| Error::Limit("reference request allocation"))?;
        bytes.extend(b"GBRU");
        bytes.extend(REF_UPDATE_PROFILE.to_be_bytes());
        bytes.push(PURPOSE_REBASE_PUBLISH);
        bytes.extend(self.project.as_bytes());
        bytes.extend(self.transaction.as_bytes());
        bytes.extend(self.operation.as_bytes());
        put_name(&mut bytes, &self.source);
        put_state(&mut bytes, self.expected_source);
        put_state(&mut bytes, self.replacement_source);
        for id in [
            self.plan_checkpoint,
            self.mapping_checkpoint,
            self.ownership_checkpoint,
            self.selected_range_commitment,
        ] {
            bytes.extend(id.as_bytes());
        }
        put_name(&mut bytes, &self.archive);
        bytes.extend(self.archive_head.as_bytes());
        match &self.onto {
            RefOnto::ObservedHead { branch, revision } => {
                bytes.push(0);
                bytes.extend(revision.as_bytes());
                put_name(&mut bytes, branch);
            }
            RefOnto::PinnedRevision { revision } => {
                bytes.push(1);
                bytes.extend(revision.as_bytes());
            }
        }
        put_name(&mut bytes, &self.candidate);
        put_name(&mut bytes, &self.workspace);
        bytes.extend(self.completion_transaction.as_bytes());
        bytes.extend((self.completion_message.len() as u16).to_be_bytes());
        bytes.extend(self.completion_message.as_bytes());
        bytes.push(self.read_guards.len() as u8);
        for guard in &self.read_guards {
            put_name(&mut bytes, &guard.branch);
            put_state(&mut bytes, guard.state);
        }
        debug_assert!(bytes.len() <= MAX_REF_UPDATE_REQUEST_BYTES);
        Ok(bytes)
    }
    /// Rejects total/field bounds, all framing and shape BEFORE creating owned
    /// input-derived names/message/guard vectors. Uses a fixed 32-slot scratch.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_REF_UPDATE_REQUEST_BYTES {
            return Err(malformed("oversized reference request"));
        }
        let mut reader = Reader::new(bytes);
        reader.header(b"GBRU")?;
        if reader.byte()? != PURPOSE_REBASE_PUBLISH {
            return Err(malformed("unsupported reference update purpose"));
        }
        let project = ProjectId::from_bytes(reader.array()?);
        let transaction = TransactionId::from_bytes(reader.array()?);
        let operation = RebaseOperationId::from_bytes(reader.array()?);
        let source = reader.name()?;
        let expected_source = reader.state()?;
        let replacement_source = reader.state()?;
        let plan_checkpoint = ContentId::from_bytes(reader.array()?);
        let mapping_checkpoint = ContentId::from_bytes(reader.array()?);
        let ownership_checkpoint = ContentId::from_bytes(reader.array()?);
        let selected_range_commitment = ContentId::from_bytes(reader.array()?);
        let archive = reader.name()?;
        let archive_head = ContentId::from_bytes(reader.array()?);
        let mode = reader.byte()?;
        let revision = ContentId::from_bytes(reader.array()?);
        let onto = match mode {
            0 => Onto::Observed {
                branch: reader.name()?,
                revision,
            },
            1 => Onto::Pinned { revision },
            _ => return Err(malformed("unsupported onto mode")),
        };
        let candidate = reader.name()?;
        let workspace = reader.name()?;
        let completion_transaction = TransactionId::from_bytes(reader.array()?);
        let completion_message = reader.message()?;
        let count = usize::from(reader.byte()?);
        if count > MAX_REF_GUARDS {
            return Err(malformed("oversized reference guard count"));
        }
        let mut guards = empty_guards();
        for guard in &mut guards[..count] {
            *guard = Guard {
                branch: reader.name()?,
                state: reader.state()?,
            };
        }
        reader.finish()?;
        check_shape(&Shape {
            source,
            expected: expected_source,
            replacement: replacement_source,
            transaction,
            completion: completion_transaction,
            mapping: mapping_checkpoint,
            archive,
            archive_head,
            onto,
            candidate,
            workspace,
            message: completion_message,
            guards: &guards[..count],
        })
        .map_err(|_| malformed("invalid reference request shape"))?;
        Ok(Self {
            project,
            transaction,
            operation,
            source: source.to_owned(),
            expected_source,
            replacement_source,
            plan_checkpoint,
            mapping_checkpoint,
            ownership_checkpoint,
            selected_range_commitment,
            archive: archive.to_owned(),
            archive_head,
            onto: match onto {
                Onto::Observed { branch, revision } => RefOnto::ObservedHead {
                    branch: branch.to_owned(),
                    revision,
                },
                Onto::Pinned { revision } => RefOnto::PinnedRevision { revision },
            },
            candidate: candidate.to_owned(),
            workspace: workspace.to_owned(),
            completion_transaction,
            completion_message: completion_message.to_owned(),
            read_guards: guards[..count]
                .iter()
                .map(|guard| RefGuard {
                    branch: guard.branch.to_owned(),
                    state: guard.state,
                })
                .collect(),
        })
    }
    pub fn commitment(&self) -> Result<ContentId> {
        Ok(hash(
            b"bimv/ref-update-request/v1\0",
            &self.canonical_bytes()?,
        ))
    }
}
impl RefUpdateEvent {
    pub fn new(request: RefUpdateRequest) -> Result<Self> {
        request.validate()?;
        Ok(Self { request })
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        let request = self.request.canonical_bytes()?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(10 + request.len())
            .map_err(|_| Error::Limit("reference event allocation"))?;
        bytes.extend(b"GBRE");
        bytes.extend(REF_UPDATE_PROFILE.to_be_bytes());
        bytes.extend((request.len() as u32).to_be_bytes());
        bytes.extend(request);
        Ok(bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_REF_UPDATE_EVENT_BYTES {
            return Err(malformed("oversized reference event"));
        }
        let mut reader = Reader::new(bytes);
        reader.header(b"GBRE")?;
        let length = u32::from_be_bytes(reader.array()?) as usize;
        if length > MAX_REF_UPDATE_REQUEST_BYTES {
            return Err(malformed("oversized event request"));
        }
        let request = reader.take(length)?;
        reader.finish()?;
        Ok(Self {
            request: RefUpdateRequest::decode(request)?,
        })
    }
    pub fn id(&self) -> Result<ContentId> {
        Ok(hash(
            b"bimv/ref-update-event/v1\0",
            &self.canonical_bytes()?,
        ))
    }
}
fn hash(domain: &[u8], bytes: &[u8]) -> ContentId {
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(bytes);
    ContentId::from_bytes(hash.finalize().into())
}
fn put_name(bytes: &mut Vec<u8>, value: &str) {
    bytes.push(value.len() as u8);
    bytes.extend(value.as_bytes());
}
fn put_state(bytes: &mut Vec<u8>, value: RefState) {
    match value {
        RefState::Absent => bytes.push(0),
        RefState::PresentEmpty => bytes.push(1),
        RefState::Present(id) => {
            bytes.push(2);
            bytes.extend(id.as_bytes());
        }
    }
}
struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(count)
            .ok_or_else(|| malformed("reference field length overflow"))?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or_else(|| malformed("truncated reference field"))?;
        self.offset = end;
        Ok(value)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("checked field length"))
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn header(&mut self, magic: &[u8; 4]) -> Result<()> {
        if self.take(4)? != magic || u16::from_be_bytes(self.array()?) != REF_UPDATE_PROFILE {
            return Err(malformed("unsupported reference framing profile"));
        }
        Ok(())
    }
    fn name(&mut self) -> Result<&'a str> {
        let count = usize::from(self.byte()?);
        if count == 0 || count > 128 {
            return Err(malformed("invalid reference branch width"));
        }
        let value = std::str::from_utf8(self.take(count)?)
            .map_err(|_| malformed("reference branch is not UTF-8"))?;
        crate::draft::branch_name(value).map_err(|_| malformed("invalid reference branch"))?;
        Ok(value)
    }
    fn message(&mut self) -> Result<&'a str> {
        let count = usize::from(u16::from_be_bytes(self.array()?));
        if count > MAX_MESSAGE_BYTES {
            return Err(malformed("oversized reference completion message"));
        }
        std::str::from_utf8(self.take(count)?)
            .map_err(|_| malformed("reference completion message is not UTF-8"))
    }
    fn state(&mut self) -> Result<RefState> {
        match self.byte()? {
            0 => Ok(RefState::Absent),
            1 => Ok(RefState::PresentEmpty),
            2 => Ok(RefState::Present(ContentId::from_bytes(self.array()?))),
            _ => Err(malformed("unsupported reference state")),
        }
    }
    fn finish(self) -> Result<()> {
        if self.offset != self.bytes.len() {
            return Err(malformed("trailing reference bytes"));
        }
        Ok(())
    }
}
