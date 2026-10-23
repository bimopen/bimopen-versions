// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable inspection of a signed action and its retained control history.
//! The trust anchor and any remembered checkpoint belong to the caller.
use super::{
    action::{
        ActionError, AdmittedAction, SignedAction, VerifiedAction, check_admission, verify_action,
    },
    policy::{MAX_CONTROL_RECORDS, PolicyError, PolicyState, SignedControlRecord, TrustAnchor},
};
use crate::ContentId;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const DOSSIER_PROFILE: u16 = 1;

/// Public evidence only. This object deliberately cannot supply its own trust root.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorityDossier {
    pub profile: u16,
    #[serde(deserialize_with = "deserialize_controls")]
    pub controls: Vec<SignedControlRecord>,
    pub action: SignedAction,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PresentedPolicyDecision {
    Eligible { evidence: AdmittedAction },
    Denied { reason: String },
}

/// Eligibility is limited to the presented, verified chain. It is not an
/// authenticated assertion that this chain is the latest shared policy.
#[derive(Clone, Debug, Serialize)]
pub struct DossierEvaluation {
    pub signed_content: ContentId,
    pub historical: VerifiedAction,
    pub presented_policy: ContentId,
    pub remembered_checkpoint_verified: bool,
    pub presented_policy_decision: PresentedPolicyDecision,
}

#[derive(Debug, Error)]
pub enum DossierError {
    #[error("unsupported authority dossier profile")]
    Profile,
    #[error("authority dossier exceeds the control record bound")]
    Limit,
    #[error("the remembered checkpoint does not occur in the presented policy chain")]
    RememberedCheckpoint,
    #[error("the signing policy checkpoint does not occur in the presented policy chain")]
    SigningCheckpoint,
    #[error(transparent)]
    Policy(#[from] PolicyError),
    #[error(transparent)]
    Action(#[from] ActionError),
}

impl AuthorityDossier {
    /// Reconstruct permissions only from verified records rooted in caller trust.
    /// A remembered checkpoint prevents truncation behind that point, but cannot
    /// detect a newer revocation that the caller has never received.
    pub fn evaluate(
        &self,
        anchor: TrustAnchor,
        remembered_checkpoint: Option<ContentId>,
    ) -> Result<DossierEvaluation, DossierError> {
        if self.profile != DOSSIER_PROFILE {
            return Err(DossierError::Profile);
        }
        if self.controls.len() > MAX_CONTROL_RECORDS {
            return Err(DossierError::Limit);
        }
        let mut policy = PolicyState::new(anchor);
        let mut remembered_seen = remembered_checkpoint.is_some_and(|id| id == policy.head());
        let mut signing_policy = (self.action.body.policy == policy.head()).then(|| policy.clone());
        for control in &self.controls {
            policy.apply(control.clone())?;
            remembered_seen |= remembered_checkpoint.is_some_and(|id| id == policy.head());
            if self.action.body.policy == policy.head() {
                signing_policy = Some(policy.clone());
            }
        }
        if remembered_checkpoint.is_some() && !remembered_seen {
            return Err(DossierError::RememberedCheckpoint);
        }
        let signing_policy = signing_policy.ok_or(DossierError::SigningCheckpoint)?;
        let historical = verify_action(&self.action, &signing_policy)?;
        let presented_policy_decision =
            match check_admission(&self.action, &signing_policy, &policy) {
                Ok(evidence) => PresentedPolicyDecision::Eligible { evidence },
                Err(error) => PresentedPolicyDecision::Denied {
                    reason: error.to_string(),
                },
            };
        Ok(DossierEvaluation {
            signed_content: self.action.content_id()?,
            historical,
            presented_policy: policy.head(),
            remembered_checkpoint_verified: remembered_seen,
            presented_policy_decision,
        })
    }
}

fn deserialize_controls<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<SignedControlRecord>, D::Error> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = Vec<SignedControlRecord>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a bounded control record history")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> Result<Self::Value, A::Error> {
            let mut records = Vec::new();
            while let Some(record) = sequence.next_element::<SignedControlRecord>()? {
                if records.len() == MAX_CONTROL_RECORDS {
                    return Err(serde::de::Error::custom(
                        "control history exceeds resource bound",
                    ));
                }
                records.push(record);
            }
            Ok(records)
        }
    }
    deserializer.deserialize_seq(Visitor)
}
