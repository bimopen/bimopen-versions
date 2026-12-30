// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Atomic signed discussion events and historical author verification.

use super::{approval::branch_identity, *};
use crate::{
    ActionId, BranchId, CredentialId, DomainId,
    authority_store::AuthorityWrite,
    identity::{
        action::{CommentImportContext, Operation, SignedAction},
        dossier::PresentedPolicyDecision,
        policy::{Subject, TrustAnchor},
    },
    realization_store::{BRANCH_IDENTITIES, REALIZATION_TX},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedCommentInput {
    pub review: TransactionId,
    pub expected_head: ContentId,
    pub transaction: TransactionId,
    pub anchor: Anchor,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedCommentRequest {
    pub input: SignedCommentInput,
    pub expected_policy: ContentId,
    pub action: SignedAction,
}

pub const MAX_SIGNED_COMMENT_PACKET_BYTES: usize = 256 << 10;
const PACKET_VERSION: u16 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedCommentPacket {
    pub version: u16,
    pub revision: ContentId,
    pub request: SignedCommentRequest,
}

struct VerifiedCommentPacket {
    preparation: CommentPreparation,
    signed_content: ContentId,
    draft: CommitRequest,
    fingerprint: ContentId,
    observed_policy: ContentId,
    source_policy_decision: PresentedPolicyDecision,
}

#[derive(Debug, Serialize)]
pub struct CommentPacketObservation {
    pub review: TransactionId,
    pub opening: ContentId,
    pub revision: ContentId,
    pub expected_parent: ContentId,
    pub observed_head: Option<ContentId>,
    pub observed_status: Option<Status>,
    pub parent_matches: bool,
    pub exact_receipt_retained: bool,
    pub author: Subject,
    pub credential: CredentialId,
    pub signing_policy: ContentId,
    pub observed_policy: ContentId,
    pub source_policy_decision: PresentedPolicyDecision,
    pub action: ActionId,
}

#[derive(Debug)]
pub struct SignedCommentExport {
    pub packet: SignedCommentPacket,
    pub evidence: CommentEvidence,
}

#[derive(Debug, Serialize)]
pub struct CommentPreparation {
    pub opening: ContentId,
    pub review_branch: BranchId,
    pub operation: Operation,
}

#[derive(Debug, Serialize)]
pub struct CommentEvidence {
    pub revision: ContentId,
    pub action: ActionId,
    pub signed_content: ContentId,
    pub author: Subject,
    pub credential: CredentialId,
    pub applied_policy: ContentId,
    pub presented_policy: ContentId,
    pub presented_policy_decision: PresentedPolicyDecision,
}

#[derive(Debug, Serialize)]
pub struct SignedCommentReceipt {
    pub evidence: CommentEvidence,
    pub replayed: bool,
}

#[derive(Debug, Serialize)]
pub struct CommentImportPreparation {
    pub opening: ContentId,
    pub review_branch: BranchId,
    pub operation: Operation,
    pub sources: Vec<ContentId>,
}

#[derive(Debug, Serialize)]
pub struct CommentAttachmentPreparation {
    pub policy: ContentId,
    pub operation: Operation,
    pub sources: Vec<ContentId>,
}

#[derive(Debug, Serialize)]
pub struct CommentAttachmentReceipt {
    pub revision: ContentId,
    pub source_revision: ContentId,
    pub source_author: Subject,
    pub importer: Subject,
    pub applied_policy: ContentId,
    pub replayed: bool,
}

#[derive(Debug)]
pub struct SignedCommentAttachmentExport {
    pub packet: SignedCommentPacket,
    pub recipient_action: SignedAction,
    pub evidence: CommentAttachmentReceipt,
}

#[derive(Debug, Serialize)]
pub struct CommentImportReceipt {
    pub evidence: CommentEvidence,
    pub attribution_revision: ContentId,
    pub importer_action: ActionId,
    pub importer_content: ContentId,
    pub replayed: bool,
}

fn operation(
    project: ProjectId,
    domain: DomainId,
    branch: BranchId,
    opening: ContentId,
    input: &SignedCommentInput,
) -> Result<Operation> {
    text(&input.text, 8192)?;
    let mut content = b"bimv/review-comment-text/v1\0".to_vec();
    content.extend_from_slice(input.text.as_bytes());
    let mut anchor = b"bimv/review-comment-anchor/v1\0".to_vec();
    anchor.extend_from_slice(project.as_bytes());
    anchor.extend_from_slice(domain.as_bytes());
    anchor.extend_from_slice(branch.as_bytes());
    anchor.extend_from_slice(input.review.as_bytes());
    anchor.extend_from_slice(opening.as_bytes());
    anchor.extend_from_slice(input.expected_head.as_bytes());
    anchor.extend_from_slice(input.transaction.as_bytes());
    serde_json::to_writer(&mut anchor, &input.anchor)
        .map_err(|_| invalid("review comment anchor encoding"))?;
    Ok(Operation::Comment {
        content_root: ContentId::hash(&content),
        anchor_root: ContentId::hash(&anchor),
    })
}

fn match_action(
    action: &SignedAction,
    anchor: &TrustAnchor,
    policy: ContentId,
    expected: &Operation,
) -> Result<ContentId> {
    if action.body.project != anchor.project()
        || action.body.domain != anchor.domain()
        || action.body.policy != policy
        || &action.body.operation != expected
    {
        return Err(invalid(
            "signed comment does not match its exact text, anchor and policy",
        ));
    }
    action
        .content_id()
        .map_err(|error| invalid(&error.to_string()))
}

fn comment_draft(
    project: ProjectId,
    input: &SignedCommentInput,
    before: ContentId,
    opening: ContentId,
    action: &SignedAction,
    signed_content: ContentId,
) -> Result<CommitRequest> {
    request(
        project,
        input.review,
        input.transaction,
        Some(input.expected_head),
        Some(before),
        Event::SignedComment {
            opening,
            anchor: input.anchor.clone(),
            text: input.text.clone(),
            domain: action.body.domain,
            action: action.body.id,
            signed_content,
            applied_policy: action.body.policy,
        },
    )
}

fn recorded(
    authority: &mut AuthorityWrite<'_>,
    tx: &NativeWrite,
    action: &SignedAction,
    applied: ContentId,
) -> Result<()> {
    authority.verify_realized(tx, action, applied)?;
    let retained = authority
        .retained(tx, action)?
        .ok_or_else(|| Error::Integrity("signed review comment has no retained action".into()))?;
    if authority.sequence(retained.retained_policy)? > authority.sequence(applied)? {
        return Err(Error::Integrity(
            "signed comment precedes retained evidence".into(),
        ));
    }
    Ok(())
}

fn evidence(
    revision: ContentId,
    action: &SignedAction,
    signed_content: ContentId,
    applied_policy: ContentId,
    authority: &AuthorityWrite<'_>,
    decision: PresentedPolicyDecision,
) -> CommentEvidence {
    CommentEvidence {
        revision,
        action: action.body.id,
        signed_content,
        author: action.body.actor,
        credential: action.body.credential,
        applied_policy,
        presented_policy: authority.head(),
        presented_policy_decision: decision,
    }
}

impl Repository {
    fn prepare_comment(
        &self,
        domain: DomainId,
        input: &SignedCommentInput,
    ) -> Result<(CommentPreparation, ContentId)> {
        let (opening, before, proposal) =
            self.review_append_base(input.review, input.expected_head)?;
        self.check_comment_anchor(&proposal, &input.anchor)?;
        let read = self.db.begin_read()?;
        if !schema::read_profile(&read)?.has_realizations() {
            return Err(invalid(
                "signed comments require a registered review branch identity",
            ));
        }
        let review_branch = branch_identity(
            &read.open_table(BRANCH_IDENTITIES)?,
            &branch(input.review),
            domain,
        )?;
        let operation = operation(self.project(), domain, review_branch, opening, input)?;
        Ok((
            CommentPreparation {
                opening,
                review_branch,
                operation,
            },
            before,
        ))
    }

    /// Prepare exact comment commitments for an open review and a bound branch.
    pub fn prepare_signed_review_comment(
        &self,
        domain: DomainId,
        input: &SignedCommentInput,
    ) -> Result<CommentPreparation> {
        let (prepared, _) = self.prepare_comment(domain, input)?;
        if self.head(&branch(input.review))? != Some(input.expected_head) {
            return Err(Error::HeadChanged);
        }
        Ok(prepared)
    }

    /// Append the signed comment and retain the envelope in one native write.
    pub fn add_signed_review_comment(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        submitted: &SignedCommentRequest,
    ) -> Result<SignedCommentReceipt> {
        self.append_signed_review_comment(anchor, remembered, submitted, None)
    }

    /// Receive a signed comment at its exact original parent and policy.
    /// A different reconstructed revision aborts before retaining any writes.
    pub fn import_signed_review_comment(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        packet: &SignedCommentPacket,
    ) -> Result<SignedCommentReceipt> {
        if packet.version != PACKET_VERSION {
            return Err(invalid("unsupported signed comment packet version"));
        }
        self.append_signed_review_comment(
            anchor,
            remembered,
            &packet.request,
            Some(packet.revision),
        )
    }

    /// Verify a remote packet at its signing checkpoint and observe the local
    /// discussion head and source policy decision. This does not append or admit an event.
    pub fn inspect_signed_comment_packet(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        packet: &SignedCommentPacket,
    ) -> Result<CommentPacketObservation> {
        let VerifiedCommentPacket {
            preparation,
            draft,
            fingerprint,
            observed_policy,
            source_policy_decision,
            ..
        } = self.verify_comment_packet(anchor, remembered, packet)?;
        let tx = self.db.begin_read()?;
        let exact_receipt_retained = match self.read_exact_draft_receipt(&tx, &draft, fingerprint) {
            Ok(Some(receipt)) if receipt.revision == packet.revision => true,
            Ok(Some(_)) => {
                return Err(Error::Integrity(
                    "retained comment receipt names a different revision".into(),
                ));
            }
            Ok(None) | Err(Error::TransactionReused) => false,
            Err(error) => return Err(error),
        };
        let input = &packet.request.input;
        let observed_head = match Self::head_from_read(&tx, &draft.branch) {
            Ok(head) => head,
            Err(Error::BranchMissing(_)) => None,
            Err(error) => return Err(error),
        };
        let observed_status = if let Some(head) = observed_head {
            let (item, _) = self.review_event(input.review, head)?;
            if item.opening() != preparation.opening {
                return Err(Error::Integrity(
                    "observed discussion head has a different opening".into(),
                ));
            }
            Some(item.event.status())
        } else {
            None
        };
        let action = &packet.request.action.body;
        Ok(CommentPacketObservation {
            review: input.review,
            opening: preparation.opening,
            revision: packet.revision,
            expected_parent: input.expected_head,
            observed_head,
            observed_status,
            parent_matches: observed_head == Some(input.expected_head),
            exact_receipt_retained,
            author: action.actor,
            credential: action.credential,
            signing_policy: action.policy,
            observed_policy,
            source_policy_decision,
            action: action.id,
        })
    }

    fn verify_comment_packet(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        packet: &SignedCommentPacket,
    ) -> Result<VerifiedCommentPacket> {
        if packet.version != PACKET_VERSION {
            return Err(invalid("unsupported signed comment packet version"));
        }
        let input = &packet.request.input;
        let (prepared, before) = self.prepare_comment(anchor.domain(), input)?;
        let source_content = match_action(
            &packet.request.action,
            anchor,
            packet.request.expected_policy,
            &prepared.operation,
        )?;
        let (observed_policy, source_policy_decision) =
            self.evaluate_historical_authority_action(anchor, &packet.request.action, remembered)?;
        let draft = comment_draft(
            self.project(),
            input,
            before,
            prepared.opening,
            &packet.request.action,
            source_content,
        )?;
        let fingerprint = ContentId::hash(&draft::request_bytes(
            self.project(),
            &draft,
            self.draft_limits(),
        )?);
        // Review revisions contain exactly one canonical event leaf.
        // Rebuild its commitment without staging an event or checking out its parent.
        let [change] = draft.changes.as_slice() else {
            return Err(Error::Integrity(
                "signed comment has multiple event changes".into(),
            ));
        };
        let value = change
            .value
            .as_deref()
            .ok_or_else(|| Error::Integrity("signed comment has no retained event value".into()))?;
        let root = ContentId::hash(
            &tree::Node {
                key: change.element,
                value: Self::blob_id(value),
                left: None,
                right: None,
            }
            .encode(),
        );
        let revision = crate::Revision {
            project: self.project(),
            transaction: draft.transaction,
            parent: draft.expected_head,
            root: Some(root),
            request: fingerprint,
            message: draft.message.clone(),
        };
        if ContentId::hash(&revision.encode()) != packet.revision {
            return Err(Error::Integrity(
                "signed comment packet revision differs from reconstructed revision".into(),
            ));
        }
        Ok(VerifiedCommentPacket {
            preparation: prepared,
            signed_content: source_content,
            draft,
            fingerprint,
            observed_policy,
            source_policy_decision,
        })
    }

    /// Prepare a recipient signature for importing one exact signed comment.
    pub fn prepare_signed_comment_import(
        &self,
        anchor: &TrustAnchor,
        packet: &SignedCommentPacket,
        import_transaction: TransactionId,
    ) -> Result<CommentImportPreparation> {
        self.prepare_signed_comment_import_with_checkpoint(anchor, None, packet, import_transaction)
    }

    /// Prepare an import against a trusted minimum authority checkpoint.
    pub fn prepare_signed_comment_import_with_checkpoint(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        packet: &SignedCommentPacket,
        import_transaction: TransactionId,
    ) -> Result<CommentImportPreparation> {
        let (preparation, observed_policy) =
            self.comment_import_context(anchor, remembered, packet, import_transaction)?;
        let head = self.head(&branch(packet.request.input.review))?;
        // A legacy exact import may already have retained the comment at
        // the tip. It can still receive attribution at that exact revision.
        if head != Some(packet.request.input.expected_head) && head != Some(packet.revision) {
            return Err(Error::HeadChanged);
        }
        if observed_policy != packet.request.expected_policy {
            return Err(invalid("comment import policy head changed"));
        }
        Ok(preparation)
    }

    /// Prepare a distinct attachment intent at an exact open discussion head.
    /// The caller must supply the independently pinned minimum authority checkpoint.
    pub fn prepare_signed_comment_attachment(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        packet: &SignedCommentPacket,
        expected_head: ContentId,
        transaction: TransactionId,
    ) -> Result<CommentAttachmentPreparation> {
        let input = &packet.request.input;
        if transaction == input.transaction {
            return Err(invalid(
                "comment attachment requires a distinct local transaction",
            ));
        }
        let verified = self.verify_comment_packet(anchor, remembered, packet)?;
        if let PresentedPolicyDecision::Denied { reason } = verified.source_policy_decision {
            return Err(invalid(&format!(
                "comment is ineligible under the observed policy: {reason}"
            )));
        }
        let (opening, _, _) = self.review_append_base(input.review, expected_head)?;
        if opening != verified.preparation.opening {
            return Err(invalid(
                "comment attachment requires the original review opening",
            ));
        }
        if self.head(&branch(input.review))? != Some(expected_head) {
            return Err(Error::HeadChanged);
        }
        let context = CommentImportContext {
            review: input.review,
            review_branch: verified.preparation.review_branch,
            opening,
            observed_head: expected_head,
            source_revision: packet.revision,
            source_action: packet.request.action.body.id,
            source_content: verified.signed_content,
            import_transaction: transaction,
        };
        let mut sources = vec![context.source_content, context.source_revision];
        sources.sort_unstable();
        sources.dedup();
        Ok(CommentAttachmentPreparation {
            policy: verified.observed_policy,
            operation: Operation::CommentAttachment(context),
            sources,
        })
    }

    /// Atomically attach a verified offline packet at the signed discussion head.
    pub fn attach_signed_review_comment(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        packet: &SignedCommentPacket,
        importer: &SignedAction,
    ) -> Result<CommentAttachmentReceipt> {
        self.apply_comment_attachment(anchor, remembered, packet, importer, None)
    }

    /// Verify both retained actions for one exact attachment and recover its packet.
    /// The exact receipt must exist before any native write can be attempted.
    pub fn export_signed_comment_attachment(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        review: TransactionId,
        revision: ContentId,
    ) -> Result<SignedCommentAttachmentExport> {
        let (item, _) = self.review_event(review, revision)?;
        let Event::CommentAttachment {
            opening,
            packet,
            importer_action,
            importer_content,
            applied_policy,
        } = item.event
        else {
            return Err(invalid(
                "review revision is not a signed comment attachment",
            ));
        };
        if packet.request.input.review != review {
            return Err(Error::Integrity(
                "attachment packet belongs to a different review".into(),
            ));
        }
        let retained = self.retained_action(anchor.domain(), importer_action)?;
        let action = &retained.action;
        let Operation::CommentAttachment(intent) = &action.body.operation else {
            return Err(Error::Integrity(
                "retained action is not a comment attachment".into(),
            ));
        };
        if intent.opening != opening
            || Some(intent.observed_head) != item.parent
            || match_action(action, anchor, applied_policy, &action.body.operation)?
                != importer_content
        {
            return Err(Error::Integrity(
                "attachment event does not match the retained action".into(),
            ));
        }
        let evidence =
            self.apply_comment_attachment(anchor, remembered, &packet, action, Some(revision))?;
        Ok(SignedCommentAttachmentExport {
            packet: *packet,
            recipient_action: retained.action,
            evidence,
        })
    }

    fn apply_comment_attachment(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        packet: &SignedCommentPacket,
        importer: &SignedAction,
        required_receipt: Option<ContentId>,
    ) -> Result<CommentAttachmentReceipt> {
        let Operation::CommentAttachment(intent) = &importer.body.operation else {
            return Err(invalid("recipient action is not a comment attachment"));
        };
        let input = &packet.request.input;
        if intent.import_transaction == input.transaction {
            return Err(invalid(
                "comment attachment requires a distinct local transaction",
            ));
        }
        let verified = self.verify_comment_packet(anchor, remembered, packet)?;
        let (opening, before, _) = self.review_append_base(input.review, intent.observed_head)?;
        if opening != verified.preparation.opening {
            return Err(invalid(
                "comment attachment requires the original review opening",
            ));
        }
        let review_branch = verified.preparation.review_branch;
        let expected = Operation::CommentAttachment(CommentImportContext {
            review: input.review,
            review_branch,
            opening,
            observed_head: intent.observed_head,
            source_revision: packet.revision,
            source_action: packet.request.action.body.id,
            source_content: verified.signed_content,
            import_transaction: intent.import_transaction,
        });
        let applied = importer.body.policy;
        let importer_content = match_action(importer, anchor, applied, &expected)?;
        let draft = request(
            self.project(),
            input.review,
            intent.import_transaction,
            Some(intent.observed_head),
            Some(before),
            Event::CommentAttachment {
                opening,
                packet: Box::new(packet.clone()),
                importer_action: importer.body.id,
                importer_content,
                applied_policy: applied,
            },
        )?;
        let fingerprint = ContentId::hash(&draft::request_bytes(
            self.project(),
            &draft,
            self.draft_limits(),
        )?);
        let retained_revision = {
            let tx = self.db.begin_read()?;
            self.read_exact_draft_receipt(&tx, &draft, fingerprint)?
                .map(|receipt| receipt.revision)
        };
        if required_receipt.is_some() && required_receipt != retained_revision {
            return Err(Error::Integrity(
                "comment attachment does not match the retained receipt".into(),
            ));
        }
        let source = &packet.request.action;
        if retained_revision.is_none() {
            self.check_attachment_uniqueness(input.review, intent.observed_head, source)?;
        }
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        check_comment_binding(&tx, input.review, anchor.domain(), review_branch)?;
        let receipt =
            self.draft_in_transaction(&tx, &draft, fingerprint, &mut tree::EditBudget::default())?;
        if let Some(revision) = required_receipt
            && (!receipt.replayed || receipt.revision != revision)
        {
            return Err(Error::Integrity(
                "comment attachment receipt changed during inspection".into(),
            ));
        }
        let mut authority = self.authority_in_transaction(&tx, anchor, remembered)?;
        for action in [source, importer] {
            if receipt.replayed {
                recorded(&mut authority, &tx, action, applied)?;
            } else {
                if authority.head() != applied {
                    return Err(invalid("comment attachment policy head changed"));
                }
                if let PresentedPolicyDecision::Denied { reason } =
                    authority.decision(&tx, action)?
                {
                    return Err(invalid(&format!(
                        "comment attachment is ineligible: {reason}"
                    )));
                }
                authority.require_action_device(&tx, action)?;
                authority.retain(&tx, action)?;
            }
        }
        if !receipt.replayed {
            tx.commit()?;
        }
        authority.finish();
        Ok(CommentAttachmentReceipt {
            revision: receipt.revision,
            source_revision: packet.revision,
            source_author: source.body.actor,
            importer: importer.body.actor,
            applied_policy: applied,
            replayed: receipt.replayed,
        })
    }

    fn check_attachment_uniqueness(
        &self,
        review: TransactionId,
        head: ContentId,
        source: &SignedAction,
    ) -> Result<()> {
        const MAX_EVENTS: usize = 4096;
        let mut cursor = Some(head);
        for _ in 0..MAX_EVENTS {
            let Some(revision) = cursor else {
                return Ok(());
            };
            let (item, _) = self.review_event(review, revision)?;
            let delivered = match &item.event {
                Event::SignedComment { domain, action, .. } => {
                    (*domain, *action) == (source.body.domain, source.body.id)
                }
                Event::CommentAttachment { packet, .. } => {
                    let body = &packet.request.action.body;
                    (body.domain, body.id) == (source.body.domain, source.body.id)
                }
                _ => false,
            };
            if delivered {
                return Err(invalid("source comment is already in this discussion"));
            }
            cursor = item.parent;
        }
        if cursor.is_none() {
            Ok(())
        } else {
            Err(Error::Limit("review attachment history scan"))
        }
    }

    fn comment_import_context(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        packet: &SignedCommentPacket,
        import_transaction: TransactionId,
    ) -> Result<(CommentImportPreparation, ContentId)> {
        let input = &packet.request.input;
        if import_transaction == input.transaction {
            return Err(invalid(
                "comment import requires a distinct local transaction",
            ));
        }
        let VerifiedCommentPacket {
            preparation: prepared,
            signed_content: source_content,
            observed_policy,
            ..
        } = self.verify_comment_packet(anchor, remembered, packet)?;
        let review_branch = prepared.review_branch;
        let context = CommentImportContext {
            review: input.review,
            review_branch,
            opening: prepared.opening,
            observed_head: input.expected_head,
            source_revision: packet.revision,
            source_action: packet.request.action.body.id,
            source_content,
            import_transaction,
        };
        let mut sources = vec![context.source_content, context.source_revision];
        sources.sort_unstable();
        sources.dedup();
        Ok((
            CommentImportPreparation {
                opening: prepared.opening,
                review_branch,
                operation: Operation::CommentImport(context),
                sources,
            },
            observed_policy,
        ))
    }

    /// Import the original signed comment and append a separate signed
    /// recipient attribution in one durable repository transaction.
    pub fn import_signed_review_comment_attributed(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        packet: &SignedCommentPacket,
        importer: &SignedAction,
    ) -> Result<CommentImportReceipt> {
        let input = &packet.request.input;
        let import_transaction = match &importer.body.operation {
            Operation::CommentImport(context) => context.import_transaction,
            _ => return Err(invalid("recipient action is not a comment import")),
        };
        let (prepared_import, _) =
            self.comment_import_context(anchor, remembered, packet, import_transaction)?;
        let importer_content = match_action(
            importer,
            anchor,
            importer.body.policy,
            &prepared_import.operation,
        )?;
        let applied = packet.request.expected_policy;
        let source_action = &packet.request.action;
        let source_content = match_action(
            source_action,
            anchor,
            applied,
            &operation(
                self.project(),
                anchor.domain(),
                prepared_import.review_branch,
                prepared_import.opening,
                input,
            )?,
        )?;
        let (prepared, before) = self.prepare_comment(anchor.domain(), input)?;
        let comment = comment_draft(
            self.project(),
            input,
            before,
            prepared.opening,
            source_action,
            source_content,
        )?;
        let comment_fingerprint = ContentId::hash(&draft::request_bytes(
            self.project(),
            &comment,
            self.draft_limits(),
        )?);
        let comment_blob = Self::blob_id(
            comment.changes[0]
                .value
                .as_deref()
                .ok_or_else(|| Error::Integrity("signed comment event is missing".into()))?,
        );
        let import_context = match &prepared_import.operation {
            Operation::CommentImport(context) => context,
            _ => unreachable!("preparation always creates a comment import"),
        };
        let attribution_event = Event::ImportAttribution {
            opening: prepared_import.opening,
            source_revision: packet.revision,
            source_action: source_action.body.id,
            source_content,
            importer_action: importer.body.id,
            importer_content,
            applied_policy: importer.body.policy,
        };
        let attribution = request(
            self.project(),
            input.review,
            import_context.import_transaction,
            Some(packet.revision),
            Some(comment_blob),
            attribution_event,
        )?;
        let attribution_fingerprint = ContentId::hash(&draft::request_bytes(
            self.project(),
            &attribution,
            self.draft_limits(),
        )?);

        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        check_comment_binding(&tx, input.review, anchor.domain(), prepared.review_branch)?;
        let mut shape = tree::EditBudget::default();
        let comment_receipt =
            self.draft_in_transaction(&tx, &comment, comment_fingerprint, &mut shape)?;
        if comment_receipt.revision != packet.revision {
            return Err(Error::Integrity(
                "signed comment packet revision differs from reconstructed revision".into(),
            ));
        }
        let attribution_receipt =
            self.draft_in_transaction(&tx, &attribution, attribution_fingerprint, &mut shape)?;
        let mut authority = self.authority_in_transaction(&tx, anchor, remembered)?;
        if comment_receipt.replayed {
            recorded(&mut authority, &tx, source_action, applied)?;
        } else if authority.head() != applied {
            return Err(invalid("comment policy head changed"));
        }
        if !attribution_receipt.replayed && authority.head() != importer.body.policy {
            return Err(invalid("importer policy head changed"));
        }
        let source_decision = authority.decision(&tx, source_action)?;
        if let PresentedPolicyDecision::Denied { ref reason } = source_decision
            && !comment_receipt.replayed
        {
            return Err(invalid(&format!(
                "comment is ineligible under the observed policy: {reason}"
            )));
        }
        let importer_decision = authority.decision(&tx, importer)?;
        if let PresentedPolicyDecision::Denied { ref reason } = importer_decision
            && !attribution_receipt.replayed
        {
            return Err(invalid(&format!(
                "importer is ineligible under the observed policy: {reason}"
            )));
        }
        if !comment_receipt.replayed {
            authority.require_action_device(&tx, source_action)?;
            authority.retain(&tx, source_action)?;
        }
        if !attribution_receipt.replayed {
            authority.require_action_device(&tx, importer)?;
            authority.retain(&tx, importer)?;
        } else {
            authority
                .retained(&tx, importer)?
                .ok_or_else(|| Error::Integrity("importer action was not retained".into()))?;
        }
        let evidence = evidence(
            packet.revision,
            source_action,
            source_content,
            applied,
            &authority,
            source_decision,
        );
        if !comment_receipt.replayed || !attribution_receipt.replayed {
            tx.commit()?;
        }
        authority.finish();
        Ok(CommentImportReceipt {
            evidence,
            attribution_revision: attribution_receipt.revision,
            importer_action: importer.body.id,
            importer_content,
            replayed: comment_receipt.replayed && attribution_receipt.replayed,
        })
    }

    fn append_signed_review_comment(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        submitted: &SignedCommentRequest,
        expected_revision: Option<ContentId>,
    ) -> Result<SignedCommentReceipt> {
        let input = &submitted.input;
        let action = &submitted.action;
        let applied = submitted.expected_policy;
        let (prepared, before) = self.prepare_comment(anchor.domain(), input)?;
        let signed_content = match_action(action, anchor, applied, &prepared.operation)?;
        let change = comment_draft(
            self.project(),
            input,
            before,
            prepared.opening,
            action,
            signed_content,
        )?;
        let fingerprint = ContentId::hash(&draft::request_bytes(
            self.project(),
            &change,
            self.draft_limits(),
        )?);
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        check_comment_binding(&tx, input.review, anchor.domain(), prepared.review_branch)?;
        if tx
            .open_table(REALIZATION_TX)?
            .get(input.transaction.as_bytes().as_slice())?
            .is_some()
        {
            return Err(Error::TransactionReused);
        }
        let receipt =
            self.draft_in_transaction(&tx, &change, fingerprint, &mut tree::EditBudget::default())?;
        if expected_revision.is_some_and(|expected| expected != receipt.revision) {
            return Err(Error::Integrity(
                "signed comment packet revision differs from reconstructed revision".into(),
            ));
        }
        let mut authority = self.authority_in_transaction(&tx, anchor, remembered)?;
        if receipt.replayed {
            recorded(&mut authority, &tx, action, applied)?;
        } else if authority.head() != applied {
            return Err(invalid("comment policy head changed"));
        }
        let decision = authority.decision(&tx, action)?;
        if !receipt.replayed {
            if let PresentedPolicyDecision::Denied { reason } = decision {
                return Err(invalid(&format!(
                    "comment is ineligible under the observed policy: {reason}"
                )));
            }
            authority.require_action_device(&tx, action)?;
            authority.retain(&tx, action)?;
        }
        let evidence = evidence(
            receipt.revision,
            action,
            signed_content,
            applied,
            &authority,
            decision,
        );
        if !receipt.replayed {
            tx.commit()?;
        }
        authority.finish();
        Ok(SignedCommentReceipt {
            evidence,
            replayed: receipt.replayed,
        })
    }

    /// Verify historical authorship and present eligibility for an exact event.
    pub fn inspect_signed_review_comment(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        review: TransactionId,
        revision: ContentId,
    ) -> Result<CommentEvidence> {
        self.export_signed_review_comment(anchor, remembered, review, revision)
            .map(|export| export.evidence)
    }

    /// Export the exact retained comment and its historically verified envelope.
    /// The recipient supplies its own trust root and preexisting review history.
    pub fn export_signed_review_comment(
        &self,
        anchor: &TrustAnchor,
        remembered: Option<ContentId>,
        review: TransactionId,
        revision: ContentId,
    ) -> Result<SignedCommentExport> {
        let (item, _) = self.review_event(review, revision)?;
        let Event::SignedComment {
            opening,
            anchor: comment_anchor,
            text: body,
            domain,
            action,
            signed_content,
            applied_policy,
        } = item.event
        else {
            return Err(invalid("review revision is not a signed comment"));
        };
        if domain != anchor.domain() {
            return Err(invalid(
                "signed comment belongs to a different authority domain",
            ));
        }
        let envelope = self.bounded_revision_envelope(revision)?;
        let input = SignedCommentInput {
            review,
            expected_head: item.parent.expect("checked signed comment parent"),
            transaction: envelope.transaction(),
            anchor: comment_anchor,
            text: body,
        };
        let (prepared, before) = self.prepare_comment(domain, &input)?;
        if prepared.opening != opening {
            return Err(Error::Integrity(
                "signed comment opening does not match its parent".into(),
            ));
        }
        let tx = self.db.begin_write()?;
        check_comment_binding(&tx, review, domain, prepared.review_branch)?;
        let mut authority = self.authority_in_transaction(&tx, anchor, remembered)?;
        let retained = authority
            .retained_by_id(&tx, domain, action)?
            .ok_or_else(|| {
                Error::Integrity("signed review comment has no retained action".into())
            })?;
        let action = &retained.action;
        if match_action(action, anchor, applied_policy, &prepared.operation)? != signed_content {
            return Err(Error::Integrity(
                "signed comment envelope does not match retained evidence".into(),
            ));
        }
        let draft = comment_draft(
            self.project(),
            &input,
            before,
            opening,
            action,
            signed_content,
        )?;
        let digest = ContentId::hash(&draft::request_bytes(
            self.project(),
            &draft,
            self.draft_limits(),
        )?);
        let receipts = tx.open_table(TRANSACTIONS)?;
        let row = receipts
            .get(input.transaction.as_bytes().as_slice())?
            .ok_or_else(|| Error::Integrity("signed comment has no transaction receipt".into()))?;
        let bytes = row.value();
        if envelope.request() != digest
            || envelope.message() != draft.message
            || bytes.len() != 64
            || &bytes[..32] != digest.as_bytes()
            || &bytes[32..] != revision.as_bytes()
        {
            return Err(Error::Integrity(
                "signed comment does not match its transaction receipt".into(),
            ));
        }
        recorded(&mut authority, &tx, action, applied_policy)?;
        let decision = authority.decision(&tx, action)?;
        let evidence = evidence(
            revision,
            action,
            signed_content,
            applied_policy,
            &authority,
            decision,
        );
        authority.finish();
        Ok(SignedCommentExport {
            packet: SignedCommentPacket {
                version: PACKET_VERSION,
                revision,
                request: SignedCommentRequest {
                    input,
                    expected_policy: applied_policy,
                    action: retained.action,
                },
            },
            evidence,
        })
    }
}

fn check_comment_binding(
    tx: &NativeWrite,
    review: TransactionId,
    domain: DomainId,
    expected: BranchId,
) -> Result<()> {
    if !schema::write_profile(tx)?.has_realizations() {
        return Err(invalid(
            "signed comments require a registered review branch identity",
        ));
    }
    if branch_identity(&tx.open_table(BRANCH_IDENTITIES)?, &branch(review), domain)? != expected {
        return Err(invalid("signed comment review binding changed"));
    }
    Ok(())
}
