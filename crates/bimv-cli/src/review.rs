// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use bimv_core::{
    ActionId, ContentId, CredentialId, DomainId, NodeId, ProjectId, Repository, SessionId,
    TransactionId, UserId,
    identity::{
        action::{ACTION_VERSION, ActionBody, CANONICAL_PROFILE, Operation, SignedAction},
        policy::Subject,
    },
    review::{
        Anchor, ApprovalRequest, ApprovalSelection, MAX_SIGNED_COMMENT_PACKET_BYTES, Proposal,
        PublicationEvidence, PublicationRequest, ReplacementRequest, SignedCommentInput,
        SignedCommentPacket, SignedCommentRequest,
    },
    revision_graph::GraphLimits,
};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::path::PathBuf;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const COMMENT_ATTACHMENT_BUNDLE_BYTES: u64 = MAX_SIGNED_COMMENT_PACKET_BYTES as u64 + (64 << 10);
const COMMENT_ATTACHMENT_BUNDLE_VERSION: u32 = 1;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CommentAttachmentBundle {
    version: u32,
    packet: SignedCommentPacket,
    recipient_action: SignedAction,
}

#[derive(Subcommand)]
pub(crate) enum ReviewCommand {
    /// List local proposals and whether their source and destination heads moved.
    List {
        path: PathBuf,
        /// Exclusive review ID cursor returned by the previous page.
        #[arg(long)]
        after: Option<TransactionId>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Open an unattributed proposal at exact source and destination heads.
    Open {
        path: PathBuf,
        #[arg(long)]
        transaction: TransactionId,
        #[command(flatten)]
        proposal: ProposalArgs,
    },
    /// Close an exact local review head while preserving its history.
    Close {
        path: PathBuf,
        review: TransactionId,
        #[arg(long)]
        expected_head: ContentId,
        #[arg(long)]
        transaction: TransactionId,
        #[arg(long)]
        reason: String,
    },
    /// Atomically open a fresh proposal and supersede the exact prior review head.
    Supersede {
        path: PathBuf,
        review: TransactionId,
        #[arg(long)]
        expected_head: ContentId,
        #[arg(long)]
        transaction: TransactionId,
        /// Opening transaction ID and identifier of the replacement review.
        #[arg(long)]
        replacement: TransactionId,
        #[arg(long)]
        reason: String,
        #[command(flatten)]
        proposal: ProposalArgs,
    },
    /// Add an unattributed comment at an exact review head.
    Comment {
        path: PathBuf,
        review: TransactionId,
        #[arg(long)]
        expected_head: ContentId,
        #[arg(long)]
        transaction: TransactionId,
        /// JSON anchor descriptor. Omit for a project-level comment.
        #[arg(long)]
        anchor: Option<PathBuf>,
        #[arg(long)]
        text: String,
    },
    /// Prepare an unsigned action for an exact comment and anchor.
    PrepareComment {
        path: PathBuf,
        #[command(flatten)]
        comment: CommentArgs,
        #[arg(long)]
        domain: DomainId,
        #[arg(long)]
        policy: ContentId,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Append a signed comment and retain its envelope atomically.
    AddSignedComment {
        path: PathBuf,
        #[command(flatten)]
        comment: CommentArgs,
        #[command(flatten)]
        authority: crate::AuthorityArgs,
        #[arg(long)]
        expected_policy: ContentId,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
        #[arg(long)]
        action: PathBuf,
    },
    /// Verify historical authorship of an exact signed comment.
    InspectComment {
        path: PathBuf,
        review: TransactionId,
        revision: ContentId,
        #[command(flatten)]
        authority: crate::AuthorityArgs,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
    },
    /// Export a historically verified signed comment to a new transfer file.
    ExportComment {
        path: PathBuf,
        review: TransactionId,
        revision: ContentId,
        output: PathBuf,
        #[command(flatten)]
        authority: crate::AuthorityArgs,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
    },
    /// Verify a signed comment packet and observe the local discussion head.
    InspectCommentPacket {
        path: PathBuf,
        packet: PathBuf,
        #[command(flatten)]
        authority: crate::AuthorityArgs,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
        /// Save the verified packet as evidence without attaching it.
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Receive an exact signed comment on a replica with the original parent.
    ImportComment {
        path: PathBuf,
        packet: PathBuf,
        #[command(flatten)]
        authority: crate::AuthorityArgs,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
    },
    /// Prepare a recipient signature for importing one exact signed comment.
    PrepareCommentImport {
        path: PathBuf,
        packet: PathBuf,
        #[arg(long)]
        transaction: TransactionId,
        #[command(flatten)]
        authority: crate::AuthorityArgs,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Verify a retained attachment and optionally save its original signed packet.
    InspectCommentAttachment {
        path: PathBuf,
        review: TransactionId,
        revision: ContentId,
        #[command(flatten)]
        authority: crate::AuthorityArgs,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
        #[arg(long)]
        output: Option<PathBuf>,
        /// Save the original packet and recipient action in one file.
        #[arg(long, conflicts_with = "output")]
        bundle_output: Option<PathBuf>,
    },
    /// Import a signed comment and record its recipient's signed attribution.
    ImportCommentAttributed {
        path: PathBuf,
        packet: PathBuf,
        #[command(flatten)]
        authority: crate::AuthorityArgs,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
        #[arg(long)]
        action: PathBuf,
    },
    /// Prepare a recipient signature to attach a signed offline comment.
    PrepareCommentAttachment {
        path: PathBuf,
        packet: PathBuf,
        #[arg(long)]
        expected_head: ContentId,
        #[arg(long)]
        transaction: TransactionId,
        #[command(flatten)]
        authority: crate::AuthorityArgs,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Attach an offline comment using the recipient's signed action.
    AttachComment {
        path: PathBuf,
        packet: PathBuf,
        #[command(flatten)]
        authority: crate::AuthorityArgs,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
        #[arg(long, required_unless_present = "bundle")]
        action: Option<PathBuf>,
        /// Read the packet and recipient action from a single bundle.
        #[arg(long, conflicts_with = "action")]
        bundle: bool,
    },
    /// Prepare an unsigned action and confirmation digest for the exact review candidate.
    PrepareApproval {
        path: PathBuf,
        #[command(flatten)]
        selection: ApprovalArgs,
        #[arg(long)]
        domain: DomainId,
        #[arg(long)]
        policy: ContentId,
        #[command(flatten)]
        actor: ActorArgs,
        #[command(flatten)]
        limits: crate::MaintenanceArgs,
    },
    /// Verify and retain signed approval evidence without publishing a model ref.
    RetainApproval {
        path: PathBuf,
        #[command(flatten)]
        selection: ApprovalArgs,
        #[command(flatten)]
        authority: crate::AuthorityArgs,
        #[arg(long)]
        expected_policy: ContentId,
        #[arg(long)]
        remembered_policy: Option<ContentId>,
        /// Signed action artifact produced by credentials sign-action.
        #[arg(long)]
        action: PathBuf,
        #[command(flatten)]
        limits: crate::MaintenanceArgs,
    },
    /// Prepare a publisher action from an exact set of retained approvals.
    PreparePublication {
        path: PathBuf,
        #[command(flatten)]
        publication: PublicationArgs,
        #[command(flatten)]
        actor: ActorArgs,
    },
    /// Verify the publisher signature and the exact selected approval set.
    InspectPublication {
        path: PathBuf,
        #[command(flatten)]
        publication: PublicationArgs,
        /// Signed publication action.
        #[arg(long)]
        action: PathBuf,
    },
    /// Read retained proposals and comments newest first.
    History {
        path: PathBuf,
        review: TransactionId,
        /// Inclusive immutable event cursor returned by the previous page.
        #[arg(long)]
        start: Option<ContentId>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

#[derive(Args)]
pub(crate) struct CommentArgs {
    review: TransactionId,
    #[arg(long)]
    expected_head: ContentId,
    #[arg(long)]
    transaction: TransactionId,
    #[arg(long)]
    anchor: Option<PathBuf>,
    #[arg(long)]
    text: String,
}
impl CommentArgs {
    fn input(self) -> Result<SignedCommentInput> {
        let anchor = self
            .anchor
            .map(|path| crate::public_json(path, 32 << 10))
            .transpose()?
            .unwrap_or(Anchor::Project);
        Ok(SignedCommentInput {
            review: self.review,
            expected_head: self.expected_head,
            transaction: self.transaction,
            anchor,
            text: self.text,
        })
    }
}

#[derive(Args)]
pub(crate) struct ApprovalArgs {
    review: TransactionId,
    #[arg(long)]
    expected_head: ContentId,
    #[arg(long)]
    validation_profile: ContentId,
    /// SHA-256 digest of the external validation report.
    #[arg(long)]
    validation_report: ContentId,
}
impl ApprovalArgs {
    fn selection(&self, domain: DomainId) -> ApprovalSelection {
        ApprovalSelection {
            review: self.review,
            expected_head: self.expected_head,
            domain,
            validation_profile: self.validation_profile,
            validation_report: self.validation_report,
        }
    }
}

#[derive(Args)]
pub(crate) struct ActorArgs {
    #[arg(long)]
    action: ActionId,
    #[arg(long)]
    user: UserId,
    #[arg(long)]
    credential: CredentialId,
    #[arg(long)]
    node: NodeId,
    #[arg(long)]
    session: SessionId,
}
impl ActorArgs {
    fn body(
        self,
        project: ProjectId,
        domain: DomainId,
        policy: ContentId,
        operation: Operation,
    ) -> ActionBody {
        ActionBody {
            version: ACTION_VERSION,
            profile: CANONICAL_PROFILE,
            project,
            domain,
            id: self.action,
            actor: Subject::User(self.user),
            credential: self.credential,
            node: self.node,
            session: self.session,
            policy,
            claimed_timestamp: None,
            sources: Vec::new(),
            operation,
        }
    }
}

#[derive(Args)]
pub(crate) struct PublicationArgs {
    #[command(flatten)]
    selection: ApprovalArgs,
    #[command(flatten)]
    authority: crate::AuthorityArgs,
    #[arg(long)]
    expected_policy: ContentId,
    #[arg(long)]
    remembered_policy: Option<ContentId>,
    /// Retained approval action ID. Repeat for each distinct reviewer.
    #[arg(long = "approval", required = true)]
    approvals: Vec<ActionId>,
    #[command(flatten)]
    limits: crate::MaintenanceArgs,
}
impl PublicationArgs {
    fn evaluate(
        &self,
        path: PathBuf,
        publisher: Option<&SignedAction>,
    ) -> Result<PublicationEvidence> {
        let store = crate::trust::independent_store(&self.authority.trust_store, &path)?;
        let repo = Repository::open(path)?;
        Ok(bimv_trust::repository::evaluate_review_publication(
            &store,
            &repo,
            &self.authority.anchor(&repo)?,
            self.remembered_policy,
            &PublicationRequest {
                selection: self.selection.selection(self.authority.domain),
                expected_policy: self.expected_policy,
                approvals: self.approvals.clone(),
            },
            publisher,
            self.limits.limits(),
        )?)
    }
}

#[derive(Args)]
pub(crate) struct ProposalArgs {
    #[arg(long)]
    source_branch: String,
    #[arg(long)]
    source: ContentId,
    #[arg(long, default_value = "main")]
    destination_branch: String,
    #[arg(long)]
    destination: ContentId,
    #[arg(long)]
    base: ContentId,
    #[arg(long)]
    candidate: Option<ContentId>,
    #[arg(long)]
    title: String,
}

impl From<ProposalArgs> for Proposal {
    fn from(args: ProposalArgs) -> Self {
        Self {
            source_branch: args.source_branch,
            source: args.source,
            destination_branch: args.destination_branch,
            destination: args.destination,
            base: args.base,
            candidate: args.candidate,
            title: args.title,
        }
    }
}

pub(crate) fn run(command: ReviewCommand) -> Result<Value> {
    let result = match command {
        ReviewCommand::List { path, after, limit } => {
            let repo = Repository::open(path)?;
            serde_json::to_value(repo.local_review_list(after, limit)?)?
        }
        ReviewCommand::Open {
            path,
            transaction,
            proposal,
        } => {
            let repo = Repository::open(path)?;
            let receipt =
                repo.open_local_review(transaction, proposal.into(), GraphLimits::default())?;
            json!({"review": transaction, "receipt": receipt})
        }
        ReviewCommand::Close {
            path,
            review,
            expected_head,
            transaction,
            reason,
        } => {
            let repo = Repository::open(path)?;
            let receipt = repo.close_local_review(review, expected_head, transaction, reason)?;
            json!({"review": review, "receipt": receipt})
        }
        ReviewCommand::Supersede {
            path,
            review,
            expected_head,
            transaction,
            replacement,
            proposal,
            reason,
        } => {
            let repo = Repository::open(path)?;
            let receipts = repo.replace_local_review(
                &ReplacementRequest {
                    review,
                    expected_head,
                    transaction,
                    replacement,
                    proposal: proposal.into(),
                    reason,
                },
                GraphLimits::default(),
            )?;
            json!({"review": review, "receipts": receipts})
        }
        ReviewCommand::Comment {
            path,
            review,
            expected_head,
            transaction,
            anchor,
            text,
        } => {
            let anchor = anchor
                .map(|path| crate::public_json(path, 32 << 10))
                .transpose()?
                .unwrap_or(Anchor::Project);
            let repo = Repository::open(path)?;
            let receipt =
                repo.comment_local_review(review, expected_head, transaction, anchor, text)?;
            json!({"review": review, "receipt": receipt})
        }
        ReviewCommand::PrepareComment {
            path,
            comment,
            domain,
            policy,
            actor,
        } => {
            let repo = Repository::open(path)?;
            let preparation = repo.prepare_signed_review_comment(domain, &comment.input()?)?;
            let body = actor.body(
                repo.project(),
                domain,
                policy,
                preparation.operation.clone(),
            );
            json!({"preparation":preparation,"confirmation":body.digest()?,"body":body})
        }
        ReviewCommand::AddSignedComment {
            path,
            comment,
            authority,
            expected_policy,
            remembered_policy,
            action,
        } => {
            let input = comment.input()?;
            let action = crate::public_json(action, 64 << 10)?;
            let store = crate::trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let receipt = bimv_trust::repository::add_signed_review_comment(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                remembered_policy,
                &SignedCommentRequest {
                    input,
                    expected_policy,
                    action,
                },
            )?;
            return Ok(
                json!({"local_review":receipt,"verified_user_identity":true,"shared_admission":false}),
            );
        }
        ReviewCommand::InspectComment {
            path,
            review,
            revision,
            authority,
            remembered_policy,
        } => {
            let store = crate::trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let evidence = bimv_trust::repository::inspect_signed_review_comment(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                remembered_policy,
                review,
                revision,
            )?;
            return Ok(
                json!({"local_review":evidence,"verified_user_identity":true,"shared_admission":false}),
            );
        }
        ReviewCommand::ExportComment {
            path,
            review,
            revision,
            output,
            authority,
            remembered_policy,
        } => {
            let store = crate::trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let export = bimv_trust::repository::export_signed_review_comment(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                remembered_policy,
                review,
                revision,
            )?;
            crate::credentials::PublicOutput::new(output)?
                .publish_bounded(&export.packet, MAX_SIGNED_COMMENT_PACKET_BYTES as u64)?;
            return Ok(json!({
                "local_review":export.evidence,"packet_version":export.packet.version,
                "verified_user_identity":true,"shared_admission":false
            }));
        }
        ReviewCommand::InspectCommentPacket {
            path,
            packet,
            authority,
            remembered_policy,
            output,
        } => {
            let packet: SignedCommentPacket =
                crate::public_json(packet, MAX_SIGNED_COMMENT_PACKET_BYTES as u64)?;
            let store = crate::trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let observation = bimv_trust::repository::inspect_signed_comment_packet(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                remembered_policy,
                &packet,
            )?;
            let evidence_saved = output.is_some();
            if let Some(path) = output {
                crate::credentials::PublicOutput::new(path)?
                    .publish_bounded(&packet, MAX_SIGNED_COMMENT_PACKET_BYTES as u64)?;
            }
            return Ok(json!({
                "packet_observation": observation,
                "evidence_saved": evidence_saved,
                "historical_author_verified": true,
                "shared_admission": false,
            }));
        }
        ReviewCommand::ImportComment {
            path,
            packet,
            authority,
            remembered_policy,
        } => {
            let bytes = crate::input::read_regular(
                &packet,
                MAX_SIGNED_COMMENT_PACKET_BYTES,
                "signed comment packet",
                "signed comment packet bytes",
            )?;
            let packet: SignedCommentPacket = serde_json::from_slice(&bytes)?;
            let store = crate::trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let receipt = bimv_trust::repository::import_signed_review_comment(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                remembered_policy,
                &packet,
            )?;
            return Ok(json!({
                "local_review":receipt,"verified_user_identity":true,
                "importer_attribution":"unattributed-local","shared_admission":false
            }));
        }
        ReviewCommand::PrepareCommentImport {
            path,
            packet,
            transaction,
            authority,
            actor,
        } => {
            let packet: SignedCommentPacket =
                crate::public_json(packet, MAX_SIGNED_COMMENT_PACKET_BYTES as u64)?;
            let store = crate::trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let preparation = bimv_trust::repository::prepare_signed_comment_import(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                &packet,
                transaction,
            )?;
            let mut body = actor.body(
                repo.project(),
                authority.domain,
                packet.request.expected_policy,
                preparation.operation.clone(),
            );
            body.sources = preparation.sources.clone();
            json!({
                "preparation": preparation,
                "confirmation": body.digest()?,
                "body": body
            })
        }
        ReviewCommand::InspectCommentAttachment {
            path,
            review,
            revision,
            authority,
            remembered_policy,
            output,
            bundle_output,
        } => {
            let store = crate::trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let export = bimv_trust::repository::export_signed_comment_attachment(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                remembered_policy,
                review,
                revision,
            )?;
            if let Some(path) = output {
                crate::credentials::PublicOutput::new(path)?
                    .publish_bounded(&export.packet, MAX_SIGNED_COMMENT_PACKET_BYTES as u64)?;
            }
            if let Some(path) = bundle_output {
                let bundle = CommentAttachmentBundle {
                    version: COMMENT_ATTACHMENT_BUNDLE_VERSION,
                    packet: export.packet,
                    recipient_action: export.recipient_action,
                };
                crate::credentials::PublicOutput::new(path)?
                    .publish_bounded(&bundle, COMMENT_ATTACHMENT_BUNDLE_BYTES)?;
            }
            return Ok(json!({
                "local_review":export.evidence,
                "historical_author_verified":true,
                "historical_importer_verified":true,
                "shared_admission":false
            }));
        }
        ReviewCommand::ImportCommentAttributed {
            path,
            packet,
            authority,
            remembered_policy,
            action,
        } => {
            let packet: SignedCommentPacket =
                crate::public_json(packet, MAX_SIGNED_COMMENT_PACKET_BYTES as u64)?;
            let action: SignedAction = crate::public_json(action, 64 << 10)?;
            let store = crate::trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let receipt = bimv_trust::repository::import_signed_review_comment_attributed(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                remembered_policy,
                &packet,
                &action,
            )?;
            return Ok(json!({
                "local_review":receipt,"verified_user_identity":true,
                "importer_attribution":"signed","shared_admission":false
            }));
        }
        ReviewCommand::PrepareCommentAttachment {
            path,
            packet,
            expected_head,
            transaction,
            authority,
            actor,
        } => {
            let packet: SignedCommentPacket =
                crate::public_json(packet, MAX_SIGNED_COMMENT_PACKET_BYTES as u64)?;
            let store = crate::trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let preparation = bimv_trust::repository::prepare_signed_comment_attachment(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                &packet,
                expected_head,
                transaction,
            )?;
            let mut body = actor.body(
                repo.project(),
                authority.domain,
                preparation.policy,
                preparation.operation.clone(),
            );
            body.sources = preparation.sources.clone();
            json!({"preparation": preparation,"confirmation": body.digest()?,"body": body})
        }
        ReviewCommand::AttachComment {
            path,
            packet,
            authority,
            remembered_policy,
            action,
            bundle,
        } => {
            let (packet, action) = if bundle {
                let bundle: CommentAttachmentBundle =
                    crate::public_json(packet, COMMENT_ATTACHMENT_BUNDLE_BYTES)?;
                if bundle.version != COMMENT_ATTACHMENT_BUNDLE_VERSION {
                    return Err("unsupported comment attachment bundle version".into());
                }
                (bundle.packet, bundle.recipient_action)
            } else {
                let action = action.ok_or("a separate comment packet requires --action")?;
                (
                    crate::public_json(packet, MAX_SIGNED_COMMENT_PACKET_BYTES as u64)?,
                    crate::public_json(action, 64 << 10)?,
                )
            };
            let store = crate::trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let receipt = bimv_trust::repository::attach_signed_review_comment(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                remembered_policy,
                &packet,
                &action,
            )?;
            return Ok(json!({
                "local_review":receipt,"verified_user_identity":true,
                "importer_attribution":"signed","shared_admission":false
            }));
        }
        ReviewCommand::PrepareApproval {
            path,
            selection,
            domain,
            policy,
            actor,
            limits,
        } => {
            let repo = Repository::open(path)?;
            let preparation =
                repo.prepare_review_approval(selection.selection(domain), limits.limits())?;
            let body = actor.body(
                repo.project(),
                domain,
                policy,
                Operation::Approve(preparation.context.clone()),
            );
            json!({"preparation": preparation, "confirmation": body.digest()?, "body": body})
        }
        ReviewCommand::RetainApproval {
            path,
            selection,
            authority,
            expected_policy,
            remembered_policy,
            action,
            limits,
        } => {
            let action = crate::public_json(action, 64 << 10)?;
            let store = crate::trust::independent_store(&authority.trust_store, &path)?;
            let repo = Repository::open(path)?;
            let receipt = bimv_trust::repository::retain_review_approval(
                &store,
                &repo,
                &authority.anchor(&repo)?,
                remembered_policy,
                &ApprovalRequest {
                    selection: selection.selection(authority.domain),
                    expected_policy,
                    action,
                },
                limits.limits(),
            )?;
            return Ok(json!({
                "local_review": receipt,
                "verified_user_identity": true,
                "approval_evidence_verified": true,
                "semantically_validated": false,
                "model_ref_published": false,
                "shared_admission": false
            }));
        }
        ReviewCommand::PreparePublication {
            path,
            publication,
            actor,
        } => {
            let evidence = publication.evaluate(path, None)?;
            let body = actor.body(
                publication.authority.project,
                publication.authority.domain,
                evidence.presented_policy,
                evidence.operation.clone(),
            );
            return Ok(json!({
                "local_review":{"evidence": evidence, "confirmation": body.digest()?, "body": body},
                "approval_set_verified":true, "publisher_identity_verified":false,
                "model_ref_published":false, "shared_admission":false
            }));
        }
        ReviewCommand::InspectPublication {
            path,
            publication,
            action,
        } => {
            let publisher = crate::public_json(action, 64 << 10)?;
            let evidence = publication.evaluate(path, Some(&publisher))?;
            return Ok(json!({
                "local_review": evidence,
                "approval_set_verified":true, "publisher_identity_verified":true,
                "model_ref_published":false, "shared_admission":false
            }));
        }
        ReviewCommand::History {
            path,
            review,
            start,
            limit,
        } => {
            let repo = Repository::open(path)?;
            serde_json::to_value(repo.local_review_history(review, start, limit)?)?
        }
    };
    Ok(
        json!({"local_review": result, "verified_user_identity": false, "approved": false, "semantically_validated": false, "shared_admission": false}),
    )
}
