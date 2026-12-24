// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use bimv_core::{
    ActionId, BranchId, ContentId, DomainId, NodeId, ProjectId, SessionId, UserId,
    identity::{
        action::{
            ACTION_VERSION, ActionBody, CANONICAL_PROFILE, EditIntent, Operation, SigningIntent,
            sign_action,
        },
        crypto::{MemorySigner, Signer},
        dossier::{AuthorityDossier, DOSSIER_PROFILE, DossierError, PresentedPolicyDecision},
        policy::{ControlChange, Permission, PolicyState, Subject, TrustAnchor},
    },
};

fn confirm_control(
    policy: &PolicyState,
    change: ControlChange,
    signer: &mut impl Signer,
) -> bimv_core::identity::policy::SignedControlRecord {
    let digest = policy
        .prepare_control(change.clone(), signer.public_key().credential_id())
        .digest()
        .unwrap();
    policy.create_control(change, signer, digest).unwrap()
}

fn fixture() -> (AuthorityDossier, TrustAnchor, PolicyState, MemorySigner) {
    // Public deterministic test fixtures; never production credential material.
    let mut root = MemorySigner::from_seed([1; 32]);
    let mut user = MemorySigner::from_seed([2; 32]);
    let project = ProjectId::from_bytes([3; 16]);
    let domain = DomainId::from_bytes([4; 16]);
    let actor = Subject::User(UserId::from_bytes([5; 16]));
    let anchor = TrustAnchor::new(project, domain, root.public_key());
    let mut policy = PolicyState::new(anchor.clone());
    let record = confirm_control(
        &policy,
        ControlChange::Enroll {
            subject: actor,
            public_key: user.public_key(),
            permissions: vec![Permission::Edit],
        },
        &mut root,
    );
    policy.apply(record).unwrap();
    let body = ActionBody {
        version: ACTION_VERSION,
        profile: CANONICAL_PROFILE,
        project,
        domain,
        id: ActionId::from_bytes([6; 16]),
        actor,
        credential: user.public_key().credential_id(),
        node: NodeId::from_bytes([7; 16]),
        session: SessionId::from_bytes([8; 16]),
        policy: policy.head(),
        claimed_timestamp: None,
        sources: vec![],
        operation: Operation::Edit(EditIntent {
            branch: BranchId::from_bytes([9; 16]),
            observed_base: ContentId::hash(b"base"),
            read_set: ContentId::hash(b"reads"),
            change_set: ContentId::hash(b"changes"),
            resource_root: ContentId::hash(b"resources"),
        }),
    };
    let action = sign_action(body, &mut user, SigningIntent::Routine).unwrap();
    let dossier = AuthorityDossier {
        profile: DOSSIER_PROFILE,
        controls: policy.records().to_vec(),
        action,
    };
    (dossier, anchor, policy, root)
}

#[test]
fn independent_public_roundtrip_and_explicit_trust() {
    let (dossier, anchor, policy, _) = fixture();
    let public_bytes = serde_json::to_vec(&dossier).unwrap();
    let imported: AuthorityDossier = serde_json::from_slice(&public_bytes).unwrap();
    let report = imported
        .evaluate(anchor.clone(), Some(policy.head()))
        .unwrap();
    assert!(matches!(
        report.presented_policy_decision,
        PresentedPolicyDecision::Eligible { .. }
    ));
    assert!(report.remembered_checkpoint_verified);
    assert_eq!(report.signed_content, dossier.action.content_id().unwrap());
    let forged_root = MemorySigner::from_seed([99; 32]);
    let other_anchor =
        TrustAnchor::new(anchor.project(), anchor.domain(), forged_root.public_key());
    assert!(imported.evaluate(other_anchor, None).is_err());
}

#[test]
fn later_revocation_retains_attribution_but_denies_presented_policy_eligibility() {
    let (mut dossier, anchor, mut policy, mut root) = fixture();
    let signed_at = policy.head();
    let record = confirm_control(
        &policy,
        ControlChange::Revoke {
            credential: dossier.action.body.credential,
        },
        &mut root,
    );
    policy.apply(record).unwrap();
    dossier.controls = policy.records().to_vec();
    let report = dossier.evaluate(anchor, Some(signed_at)).unwrap();
    assert_eq!(report.historical.signing_policy, signed_at);
    assert_eq!(report.presented_policy, policy.head());
    assert!(matches!(
        report.presented_policy_decision,
        PresentedPolicyDecision::Denied { .. }
    ));
}

#[test]
fn remembered_checkpoint_prevents_silent_tail_truncation() {
    let (dossier, anchor, mut policy, mut root) = fixture();
    let record = confirm_control(
        &policy,
        ControlChange::Revoke {
            credential: dossier.action.body.credential,
        },
        &mut root,
    );
    policy.apply(record).unwrap();
    assert!(matches!(
        dossier.evaluate(anchor.clone(), Some(policy.head())),
        Err(DossierError::RememberedCheckpoint)
    ));
    // With no remembered tail, this old chain is valid evidence with explicitly limited freshness.
    assert!(dossier.evaluate(anchor, None).is_ok());
}

#[test]
fn same_project_different_authority_domain_is_not_accepted() {
    let (dossier, anchor, _, _) = fixture();
    let other = TrustAnchor::new(
        anchor.project(),
        DomainId::from_bytes([42; 16]),
        *anchor.root(),
    );
    assert!(dossier.evaluate(other, None).is_err());
}

#[test]
fn content_tampering_and_missing_signing_checkpoint_fail_closed() {
    let (mut dossier, anchor, _, _) = fixture();
    dossier.action.body.claimed_timestamp = Some(0);
    assert!(dossier.evaluate(anchor.clone(), None).is_err());
    dossier.action.body.policy = ContentId::hash(b"missing checkpoint");
    assert!(matches!(
        dossier.evaluate(anchor, None),
        Err(DossierError::SigningCheckpoint)
    ));
}

#[test]
fn malformed_transport_cannot_add_trust_or_ignore_unknown_fields() {
    let (dossier, _, _, _) = fixture();
    let mut value = serde_json::to_value(&dossier).unwrap();
    value["trusted_root"] = serde_json::json!("attacker-selected-root");
    assert!(serde_json::from_value::<AuthorityDossier>(value).is_err());
    let mut unsupported = dossier.clone();
    unsupported.profile = 99;
    let (_, anchor, _, _) = fixture();
    assert!(matches!(
        unsupported.evaluate(anchor, None),
        Err(DossierError::Profile)
    ));
}

#[test]
fn independent_policy_verification_keeps_new_revocation_despite_an_invalid_action() {
    let (mut dossier, anchor, mut policy, mut root) = fixture();
    let known = policy.head();
    let record = confirm_control(
        &policy,
        ControlChange::Revoke {
            credential: dossier.action.body.credential,
        },
        &mut root,
    );
    policy.apply(record).unwrap();
    dossier.controls = policy.records().to_vec();
    dossier.action.signature = bimv_core::identity::crypto::Signature::from_bytes([0; 64]);
    let evidence = dossier
        .verify_policy(anchor.clone(), &[anchor.head(), known])
        .unwrap();
    assert_eq!(evidence.policy().head(), policy.head());
    assert!(evidence.evaluate_action(&dossier.action).is_err());
    assert!(dossier.evaluate(anchor, Some(known)).is_err());
}

#[test]
fn missing_action_checkpoint_does_not_hide_valid_policy_but_every_trusted_floor_is_required() {
    let (mut dossier, anchor, policy, _) = fixture();
    dossier.action.body.policy = ContentId::hash(b"not a signing checkpoint");
    let evidence = dossier
        .verify_policy(anchor.clone(), &[anchor.head(), policy.head()])
        .unwrap();
    assert_eq!(evidence.policy().head(), policy.head());
    assert!(matches!(
        evidence.evaluate_action(&dossier.action),
        Err(DossierError::SigningCheckpoint)
    ));
    assert!(matches!(
        dossier.verify_policy(
            anchor.clone(),
            &[policy.head(), ContentId::hash(b"unseen floor")]
        ),
        Err(DossierError::RememberedCheckpoint)
    ));
    assert!(matches!(
        dossier.verify_policy(anchor, &[policy.head(); 17]),
        Err(DossierError::CheckpointLimit)
    ));
}
