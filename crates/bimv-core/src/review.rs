// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unattributed local proposals and immutable discussion events.

use crate::{
    Change, CommitRequest, ContentId, ElementId, Error, ProjectId, Receipt, RecordReadLimits,
    Repository, Result, TransactionId, draft,
    merge_store::{self, NativeGraph},
    native_write::NativeWrite,
    record_read::BoundedReadObjects,
    repository::{META, OBJECTS, REFS, TRANSACTIONS, read_head},
    revision_graph::{self, GraphLimits},
    schema::{self, Profile},
    tree,
};
use redb::{Durability, ReadableTable};
use serde::{Deserialize, Serialize};
use std::{
    ops::Bound::{Excluded, Included},
    time::Instant,
};

mod approval;
mod comment;
mod lifecycle;
mod publication;
pub use approval::{ApprovalPreparation, ApprovalReceipt, ApprovalRequest, ApprovalSelection};
pub use lifecycle::{ReplacementReceipt, ReplacementRequest};

pub use comment::{
    CommentAttachmentPreparation, CommentAttachmentReceipt, CommentEvidence,
    CommentImportPreparation, CommentImportReceipt, CommentPacketObservation, CommentPreparation,
    MAX_SIGNED_COMMENT_PACKET_BYTES, SignedCommentAttachmentExport, SignedCommentExport,
    SignedCommentInput, SignedCommentPacket, SignedCommentReceipt, SignedCommentRequest,
};
pub use publication::{PublicationEvidence, PublicationRequest, VerifiedReviewApproval};

const PREFIX_V1: &[u8] = b"bimv/local-review-event/v1\0";
const PREFIX_V3: &[u8] = b"bimv/local-review-event/v3\0";
const PREFIX_V4: &[u8] = b"bimv/local-review-event/v4\0";
const PREFIX_V5: &[u8] = b"bimv/local-review-event/v5\0";
const PREFIX_V2: &[u8] = b"bimv/local-review-event/v2\0";
const EVENT: ElementId = ElementId::from_bytes(*b"BimvReviewEvent1");
const MAX_EVENT: usize = 96 << 10;
const MAX_PAGE: usize = 100;

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
fn text(value: &str, limit: usize) -> Result<()> {
    if value.is_empty() || value.len() > limit || value.contains('\0') {
        return Err(invalid(
            "review text is empty, contains NUL or exceeds its limit",
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub source_branch: String,
    pub source: ContentId,
    pub destination_branch: String,
    pub destination: ContentId,
    pub base: ContentId,
    pub candidate: Option<ContentId>,
    pub title: String,
}
impl Proposal {
    fn validate(&self) -> Result<()> {
        for branch in [&self.source_branch, &self.destination_branch] {
            draft::branch_name(branch)?;
            if branch.starts_with("review/") {
                return Err(invalid("review context requires model branches"));
            }
        }
        if self.source_branch == self.destination_branch {
            return Err(invalid(
                "review source and destination must be distinct branches",
            ));
        }
        text(&self.title, 512)
    }

    fn revisions(&self) -> impl Iterator<Item = ContentId> {
        [self.source, self.destination, self.base]
            .into_iter()
            .chain(self.candidate)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Anchor {
    Project,
    Branch {
        branch: String,
    },
    Revision {
        revision: ContentId,
    },
    Element {
        revision: ContentId,
        element: ElementId,
    },
    Property {
        revision: ContentId,
        element: ElementId,
        path: String,
    },
    Viewpoint {
        revision: ContentId,
        format: String,
        data: String,
    },
}
impl Anchor {
    fn validate(&self, proposal: &Proposal) -> Result<Option<(ContentId, ElementId)>> {
        let (revision, element) = match self {
            Self::Project => return Ok(None),
            Self::Branch { branch } => {
                if branch != &proposal.source_branch && branch != &proposal.destination_branch {
                    return Err(invalid("comment branch is outside the review proposal"));
                }
                return Ok(None);
            }
            Self::Revision { revision } => (*revision, None),
            Self::Element { revision, element } => (*revision, Some(*element)),
            Self::Property {
                revision,
                element,
                path,
            } => {
                text(path, 1024)?;
                (*revision, Some(*element))
            }
            Self::Viewpoint {
                revision,
                format,
                data,
            } => {
                text(format, 128)?;
                text(data, 4096)?;
                (*revision, None)
            }
        };
        if !proposal.revisions().any(|member| member == revision) {
            return Err(invalid("comment revision is outside the review proposal"));
        }
        Ok(element.map(|element| (revision, element)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRef {
    pub review: TransactionId,
    pub opening: ContentId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviousReview {
    pub review: TransactionId,
    pub opening: ContentId,
    pub head: ContentId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Open,
    Closed,
    Superseded,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Event {
    Open(Proposal),
    OpenReplacement {
        proposal: Proposal,
        previous: PreviousReview,
    },
    Comment {
        opening: ContentId,
        anchor: Anchor,
        text: String,
    },
    SignedComment {
        opening: ContentId,
        anchor: Anchor,
        text: String,
        domain: crate::DomainId,
        action: crate::ActionId,
        signed_content: ContentId,
        applied_policy: ContentId,
    },
    ImportAttribution {
        opening: ContentId,
        source_revision: ContentId,
        source_action: crate::ActionId,
        source_content: ContentId,
        importer_action: crate::ActionId,
        importer_content: ContentId,
        applied_policy: ContentId,
    },
    CommentAttachment {
        opening: ContentId,
        packet: Box<SignedCommentPacket>,
        importer_action: crate::ActionId,
        importer_content: ContentId,
        applied_policy: ContentId,
    },
    Close {
        opening: ContentId,
        reason: String,
    },
    Supersede {
        opening: ContentId,
        replacement: ReviewRef,
        reason: String,
    },
}
impl Event {
    fn status(&self) -> Status {
        match self {
            Self::Open(_)
            | Self::OpenReplacement { .. }
            | Self::Comment { .. }
            | Self::SignedComment { .. }
            | Self::ImportAttribution { .. }
            | Self::CommentAttachment { .. } => Status::Open,
            Self::Close { .. } => Status::Closed,
            Self::Supersede { .. } => Status::Superseded,
        }
    }
    fn comment_anchor(&self) -> Option<&Anchor> {
        match self {
            Self::Comment { anchor, .. } | Self::SignedComment { anchor, .. } => Some(anchor),
            Self::CommentAttachment { packet, .. } => Some(&packet.request.input.anchor),
            _ => None,
        }
    }
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    project: ProjectId,
    review: TransactionId,
    event: Event,
}
impl Stored {
    fn encode(&self) -> Result<Vec<u8>> {
        let prefix = match &self.event {
            Event::Open(proposal) => {
                proposal.validate()?;
                PREFIX_V1
            }
            Event::Comment { text: body, .. } => {
                text(body, 8192)?;
                PREFIX_V1
            }
            Event::SignedComment { text: body, .. } => {
                text(body, 8192)?;
                PREFIX_V3
            }
            Event::ImportAttribution { .. } => PREFIX_V4,
            Event::CommentAttachment { packet, .. } => {
                text(&packet.request.input.text, 8192)?;
                PREFIX_V5
            }
            Event::OpenReplacement { proposal, .. } => {
                proposal.validate()?;
                PREFIX_V2
            }
            Event::Close { reason, .. } | Event::Supersede { reason, .. } => {
                text(reason, 1024)?;
                PREFIX_V2
            }
        };
        let mut bytes = prefix.to_vec();
        serde_json::to_writer(&mut bytes, self).map_err(|_| invalid("review event encoding"))?;
        if bytes.len() > MAX_EVENT {
            return Err(Error::Limit("review event bytes"));
        }
        Ok(bytes)
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let body = bytes
            .strip_prefix(PREFIX_V1)
            .or_else(|| bytes.strip_prefix(PREFIX_V2))
            .or_else(|| bytes.strip_prefix(PREFIX_V3))
            .or_else(|| bytes.strip_prefix(PREFIX_V4))
            .or_else(|| bytes.strip_prefix(PREFIX_V5))
            .ok_or_else(|| invalid("unknown review event version"))?;
        let event: Self =
            serde_json::from_slice(body).map_err(|_| invalid("invalid review event"))?;
        if event.encode()?.as_slice() != bytes {
            return Err(Error::Integrity("noncanonical review event".into()));
        }
        Ok(event)
    }
}

#[derive(Debug, Serialize)]
pub struct HistoryItem {
    pub revision: ContentId,
    pub parent: Option<ContentId>,
    pub event: Event,
}
impl HistoryItem {
    fn opening(&self) -> ContentId {
        match self.event {
            Event::Open(_) | Event::OpenReplacement { .. } => self.revision,
            Event::Comment { opening, .. }
            | Event::SignedComment { opening, .. }
            | Event::ImportAttribution { opening, .. }
            | Event::CommentAttachment { opening, .. }
            | Event::Close { opening, .. }
            | Event::Supersede { opening, .. } => opening,
        }
    }
}
#[derive(Debug, Serialize)]
pub struct HistoryPage {
    pub review: TransactionId,
    pub head: ContentId,
    pub opening: ContentId,
    pub proposal: Proposal,
    pub status: Status,
    pub replaces: Option<PreviousReview>,
    pub replacement: Option<ReviewRef>,
    pub observed_source: Option<ContentId>,
    pub observed_destination: Option<ContentId>,
    pub heads_match_proposal: bool,
    pub events: Vec<HistoryItem>,
    pub next: Option<ContentId>,
}

/// A bounded summary of one retained local review proposal.
#[derive(Debug, Serialize)]
pub struct ReviewSummary {
    pub review: TransactionId,
    pub head: ContentId,
    pub opening: ContentId,
    pub title: String,
    pub source_branch: String,
    pub source: ContentId,
    pub destination_branch: String,
    pub destination: ContentId,
    pub status: Status,
    pub observed_source: Option<ContentId>,
    pub observed_destination: Option<ContentId>,
    pub heads_match_proposal: bool,
}

/// One name-ordered page of local review proposals.
#[derive(Debug, Serialize)]
pub struct ReviewListPage {
    pub reviews: Vec<ReviewSummary>,
    /// Exclusive cursor for the next page.
    pub next_after: Option<TransactionId>,
}

fn branch(review: TransactionId) -> String {
    format!("review/{review}")
}

fn review_id_from_branch(name: &str) -> Result<TransactionId> {
    let id = name
        .strip_prefix("review/")
        .ok_or_else(|| Error::Integrity("invalid local review reference name".into()))?;
    let review = id
        .parse::<TransactionId>()
        .map_err(|_| Error::Integrity("invalid local review reference name".into()))?;
    if branch(review) != name {
        return Err(Error::Integrity(
            "invalid local review reference name".into(),
        ));
    }
    Ok(review)
}
fn request(
    project: ProjectId,
    review: TransactionId,
    transaction: TransactionId,
    parent: Option<ContentId>,
    expected: Option<ContentId>,
    event: Event,
) -> Result<CommitRequest> {
    let message = match &event {
        Event::Open(_) => "Open local review",
        Event::OpenReplacement { .. } => "Open replacement review",
        Event::Close { .. } => "Close local review",
        Event::Supersede { .. } => "Supersede local review",
        Event::Comment { .. } => "Add local review comment",
        Event::SignedComment { .. } => "Add signed review comment",
        Event::ImportAttribution { .. } => "Record signed comment import",
        Event::CommentAttachment { .. } => "Attach offline review comment",
    };
    Ok(CommitRequest {
        branch: branch(review),
        transaction,
        expected_head: parent,
        changes: vec![Change {
            element: EVENT,
            expected,
            value: Some(
                Stored {
                    project,
                    review,
                    event,
                }
                .encode()?,
            ),
        }],
        message: message.into(),
    })
}

fn stage_open_ref(tx: &NativeWrite, request: &CommitRequest, proposal: &Proposal) -> Result<()> {
    let retained = tx
        .open_table(TRANSACTIONS)?
        .get(request.transaction.as_bytes().as_slice())?
        .is_some();
    if !retained {
        let mut refs = tx.open_table(REFS)?;
        if refs.get(request.branch.as_str())?.is_some() {
            return Err(Error::BranchExists(request.branch.clone()));
        }
        for (name, expected) in [
            (proposal.source_branch.as_str(), proposal.source),
            (proposal.destination_branch.as_str(), proposal.destination),
        ] {
            let current = refs
                .get(name)?
                .ok_or_else(|| Error::BranchMissing(name.into()))?;
            if read_head(current.value())? != Some(expected) {
                return Err(Error::HeadChanged);
            }
        }
        refs.insert(request.branch.as_str(), &[][..])?;
    }
    Ok(())
}

impl Repository {
    /// Atomically create an immutable proposal on a dedicated review branch.
    /// This only records observed model revisions and has no approval authority.
    pub fn open_local_review(
        &self,
        review: TransactionId,
        proposal: Proposal,
        limits: GraphLimits,
    ) -> Result<Receipt> {
        let request = request(
            self.project(),
            review,
            review,
            None,
            None,
            Event::Open(proposal.clone()),
        )?;
        if let Some(receipt) = self.retained_draft_receipt(&request)? {
            for revision in proposal.revisions() {
                self.bounded_revision_envelope(revision)?;
            }
            return Ok(receipt);
        }
        self.check_review_graph(&proposal, limits)?;
        let digest = ContentId::hash(&draft::request_bytes(
            self.project(),
            &request,
            self.draft_limits(),
        )?);
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        if schema::write_profile(&tx)?.base() != Profile::Draft {
            return Err(invalid("review requires the LocalDraft profile"));
        }
        stage_open_ref(&tx, &request, &proposal)?;
        let receipt =
            self.draft_in_transaction(&tx, &request, digest, &mut tree::EditBudget::default())?;
        if !receipt.replayed {
            tx.commit()?;
        }
        Ok(receipt)
    }

    fn check_review_graph(&self, proposal: &Proposal, limits: GraphLimits) -> Result<()> {
        let start = Instant::now();
        let read = self.db.begin_read()?;
        let profile = schema::read_profile(&read)?;
        merge_store::project(&read.open_table(META)?, self)?;
        let mut graph = NativeGraph {
            table: read.open_table(OBJECTS)?,
            dag: profile.has_dag(),
            started: start,
        };
        if !revision_graph::is_common_ancestor(
            &mut graph,
            self.project(),
            proposal.base,
            [proposal.source, proposal.destination],
            limits,
        )? {
            return Err(invalid(
                "review base is not an ancestor of both model revisions",
            ));
        }
        if let Some(candidate) = proposal.candidate
            && !revision_graph::is_ancestor(
                &mut graph,
                self.project(),
                proposal.destination,
                candidate,
                limits,
            )?
            .value
        {
            return Err(invalid(
                "review candidate does not descend from the destination",
            ));
        }
        Ok(())
    }

    fn review_event(
        &self,
        review: TransactionId,
        revision: ContentId,
    ) -> Result<(HistoryItem, ContentId)> {
        let envelope = self.bounded_revision_envelope(revision)?;
        if envelope.is_merge() {
            return Err(invalid("review history requires linear events"));
        }
        let mut event = None;
        self.visit_records(
            revision,
            RecordReadLimits {
                max_records: 1,
                max_value_bytes: MAX_EVENT,
                max_total_bytes: MAX_EVENT,
            },
            |element, bytes| {
                if element != EVENT {
                    return Err(Error::Integrity("unexpected review record address".into()));
                }
                let stored = Stored::decode(bytes)?;
                if stored.project != self.project() || stored.review != review {
                    return Err(invalid("review event belongs to a different review"));
                }
                event = Some((stored.event, Self::blob_id(bytes)));
                Ok(())
            },
        )?;
        let (event, blob) = event.ok_or_else(|| invalid("missing review event"))?;
        let parent = envelope.first_parent();
        match &event {
            Event::Open(_) | Event::OpenReplacement { .. }
                if parent.is_none() && envelope.transaction() == review => {}
            Event::Comment { .. }
            | Event::SignedComment { .. }
            | Event::ImportAttribution { .. }
            | Event::CommentAttachment { .. }
            | Event::Close { .. }
            | Event::Supersede { .. }
                if parent.is_some() => {}
            _ => return Err(invalid("invalid review event position")),
        }
        Ok((
            HistoryItem {
                revision,
                parent,
                event,
            },
            blob,
        ))
    }

    fn review_proposal(
        &self,
        review: TransactionId,
        opening: ContentId,
    ) -> Result<(Proposal, Option<PreviousReview>)> {
        let (item, _) = self.review_event(review, opening)?;
        let (proposal, previous) = match item.event {
            Event::Open(proposal) => (proposal, None),
            Event::OpenReplacement { proposal, previous } => (proposal, Some(previous)),
            _ => return Err(invalid("missing review opening proposal")),
        };
        for revision in proposal.revisions() {
            self.bounded_revision_envelope(revision)?;
        }
        Ok((proposal, previous))
    }

    fn review_append_base(
        &self,
        review: TransactionId,
        head: ContentId,
    ) -> Result<(ContentId, ContentId, Proposal)> {
        let (tip, blob) = self.review_event(review, head)?;
        if tip.event.status() != Status::Open {
            return Err(invalid("review is already closed or superseded"));
        }
        let opening = tip.opening();
        let (proposal, replaces) = self.review_proposal(review, opening)?;
        self.check_review_links(review, opening, &tip, replaces)?;
        if let Some(anchor) = tip.event.comment_anchor() {
            anchor.validate(&proposal)?;
        }
        Ok((opening, blob, proposal))
    }

    /// Append an immutable comment to an exact review head. Anchors stay bound
    /// to the original proposal even after model branches advance.
    pub fn comment_local_review(
        &self,
        review: TransactionId,
        expected_head: ContentId,
        transaction: TransactionId,
        anchor: Anchor,
        body: String,
    ) -> Result<Receipt> {
        let (opening, before, proposal) = self.review_append_base(review, expected_head)?;
        self.check_comment_anchor(&proposal, &anchor)?;
        self.commit_in_local_draft_profile(&request(
            self.project(),
            review,
            transaction,
            Some(expected_head),
            Some(before),
            Event::Comment {
                opening,
                anchor,
                text: body,
            },
        )?)
    }

    fn check_comment_anchor(&self, proposal: &Proposal, anchor: &Anchor) -> Result<()> {
        if let Some((revision, element)) = anchor.validate(proposal)? {
            let root = self.bounded_revision_envelope(revision)?.root();
            let read = self.db.begin_read()?;
            let mut store = BoundedReadObjects {
                table: read.open_table(OBJECTS)?,
                max_value_bytes: 0,
            };
            if tree::get(&mut store, root, element)?.is_none() {
                return Err(invalid(
                    "comment element is absent from its anchored revision",
                ));
            }
        }
        Ok(())
    }

    /// List local review proposals in reference-name order. The cursor is an
    /// exclusive review transaction ID; corrupt references encountered in
    /// the bounded page fail closed instead of being silently omitted.
    pub fn local_review_list(
        &self,
        after: Option<TransactionId>,
        limit: usize,
    ) -> Result<ReviewListPage> {
        if limit == 0 || limit > MAX_PAGE {
            return Err(invalid("review list limit must be between 1 and 100"));
        }

        const REVIEW_PREFIX: &str = "review/";
        // '/' is immediately before '0' in ASCII, so this interval selects
        // exactly the reserved review namespace in redb's lexical ordering.
        let after_name = after.map(branch);
        let start = after_name
            .as_deref()
            .map_or(Included(REVIEW_PREFIX), Excluded);
        let read = self.db.begin_read()?;
        let refs = read.open_table(REFS)?;
        let rows = refs.range::<&str>((start, Excluded("review0")))?;
        let mut indexed = Vec::with_capacity(limit.saturating_add(1));
        for row in rows.take(limit.saturating_add(1)) {
            let (key, value) = row?;
            let name = key.value();
            let review = review_id_from_branch(name)?;
            let head = read_head(value.value())?
                .ok_or_else(|| Error::Integrity("empty local review reference".into()))?;
            indexed.push((review, head));
        }
        let has_more = indexed.len() > limit;
        if has_more {
            indexed.pop();
        }

        let mut reviews = Vec::with_capacity(indexed.len());
        for (review, head) in indexed {
            let (tip, _) = self.review_event(review, head)?;
            let opening = tip.opening();
            let (proposal, replaces) = self.review_proposal(review, opening)?;
            self.check_review_links(review, opening, &tip, replaces)?;
            let observed = |name: &str| -> Result<Option<ContentId>> {
                refs.get(name)?
                    .map(|row| read_head(row.value()))
                    .transpose()
                    .map(Option::flatten)
            };
            let observed_source = observed(&proposal.source_branch)?;
            let observed_destination = observed(&proposal.destination_branch)?;
            let heads_match_proposal = observed_source == Some(proposal.source)
                && observed_destination == Some(proposal.destination);
            reviews.push(ReviewSummary {
                review,
                head,
                opening,
                title: proposal.title,
                source_branch: proposal.source_branch,
                source: proposal.source,
                destination_branch: proposal.destination_branch,
                destination: proposal.destination,
                status: tip.event.status(),
                observed_source,
                observed_destination,
                heads_match_proposal,
            });
        }
        let next_after = if has_more {
            reviews.last().map(|summary| summary.review)
        } else {
            None
        };
        Ok(ReviewListPage {
            reviews,
            next_after,
        })
    }

    /// Read newest-first immutable proposal and comment history. The cursor is
    /// an inclusive retained revision of this same proposal.
    pub fn local_review_history(
        &self,
        review: TransactionId,
        start: Option<ContentId>,
        limit: usize,
    ) -> Result<HistoryPage> {
        if limit == 0 || limit > MAX_PAGE {
            return Err(invalid("review page limit must be between 1 and 100"));
        }
        let head = self
            .head(&branch(review))?
            .ok_or_else(|| invalid("empty review branch"))?;
        let (tip, _) = self.review_event(review, head)?;
        let opening = tip.opening();
        let (proposal, replaces) = self.review_proposal(review, opening)?;
        let replacement = self.check_review_links(review, opening, &tip, replaces)?;
        let status = tip.event.status();
        let mut next = start.or(Some(head));
        let mut events = Vec::new();
        for _ in 0..limit {
            let Some(id) = next else { break };
            let (item, _) = self.review_event(review, id)?;
            if item.opening() != opening {
                return Err(invalid("review history opening changed"));
            }
            if let Some(anchor) = item.event.comment_anchor() {
                anchor.validate(&proposal)?;
            }
            next = item.parent;
            events.push(item);
        }
        let read = self.db.begin_read()?;
        let refs = read.open_table(REFS)?;
        let observed = |name: &str| -> Result<Option<ContentId>> {
            refs.get(name)?
                .map(|row| read_head(row.value()))
                .transpose()
                .map(Option::flatten)
        };
        let observed_source = observed(&proposal.source_branch)?;
        let observed_destination = observed(&proposal.destination_branch)?;
        let heads_match_proposal = observed_source == Some(proposal.source)
            && observed_destination == Some(proposal.destination);
        Ok(HistoryPage {
            review,
            head,
            opening,
            proposal,
            status,
            replaces,
            replacement,
            observed_source,
            observed_destination,
            heads_match_proposal,
            events,
            next,
        })
    }
}

#[cfg(test)]
mod list_tests {
    use super::*;

    #[test]
    fn local_review_list_fails_closed_on_malformed_reserved_reference() {
        let directory = tempfile::tempdir().unwrap();
        let repository = Repository::create(
            directory.path().join("repo"),
            ProjectId::from_bytes([91; 16]),
        )
        .unwrap();
        let write = repository.db.begin_write().unwrap();
        write
            .open_table(REFS)
            .unwrap()
            .insert("review/not-a-transaction-id", &[][..])
            .unwrap();
        write.commit().unwrap();

        assert!(matches!(
            repository.local_review_list(None, 20),
            Err(Error::Integrity(_))
        ));
    }
}
