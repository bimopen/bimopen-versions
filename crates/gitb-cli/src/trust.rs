// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent host trust selection, public confirmation and policy checks.
//! Project declarations and copied artifacts cannot bootstrap this store.
use super::AuthorityArgs;
use clap::Subcommand;
use gitb_core::{
    ContentId, Repository,
    identity::{
        policy::PolicyState,
        trust::{
            CheckpointAdvanceProof, MAX_CHECKPOINT_PROOF_BYTES, RootFingerprint, TRUST_PROFILE,
            TrustEnrollment,
        },
    },
};
use gitb_trust::{StoreGuard, TrustStore};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Subcommand)]
pub(crate) enum TrustCommand {
    /// Create a new independent account-local trust database; never overwrite.
    Init {
        #[arg(long)]
        trust_store: PathBuf,
    },
    /// Display an exact root context for independent fingerprint verification.
    PreparePin {
        #[command(flatten)]
        authority: AuthorityArgs,
    },
    /// Pin an independently verified root after exact context confirmation.
    PinRoot {
        #[command(flatten)]
        authority: AuthorityArgs,
        #[arg(long)]
        fingerprint: RootFingerprint,
        #[arg(long)]
        confirm: ContentId,
    },
    /// Inspect independent public pins and unresolved policy-operation barriers.
    Status {
        #[arg(long)]
        trust_store: PathBuf,
    },
    /// Remember a bounded signed policy proof under an existing independent pin.
    ObserveCheckpoint {
        #[command(flatten)]
        authority: AuthorityArgs,
        #[arg(long)]
        proof: PathBuf,
    },
    /// Retry the exact retained policy operation; never clear or reset a barrier.
    Recover {
        path: PathBuf,
        #[arg(long)]
        trust_store: PathBuf,
        #[arg(long)]
        operation: ContentId,
    },
}
fn enrollment(authority: &AuthorityArgs) -> TrustEnrollment {
    TrustEnrollment {
        profile: TRUST_PROFILE,
        project: authority.project,
        domain: authority.domain,
        root: authority.trusted_root,
    }
}
pub fn run(command: TrustCommand) -> Result<Value> {
    Ok(match command {
        TrustCommand::Init { trust_store } => {
            TrustStore::create_new(trust_store)?;
            json!({"created":true,"root_pinned":false,"shared_freshness":false})
        }
        TrustCommand::PreparePin { authority } => {
            let proposed = enrollment(&authority);
            json!({"context":proposed,"fingerprint":proposed.fingerprint(),"confirmation":proposed.digest()?,"independently_verified":false})
        }
        TrustCommand::PinRoot {
            authority,
            fingerprint,
            confirm,
        } => {
            let store = TrustStore::open_existing(&authority.trust_store)?;
            let pin = store.bootstrap(&enrollment(&authority), fingerprint, confirm)?;
            json!({"pin":pin,"external_verification_asserted_by_caller":true,"shared_freshness":false})
        }
        TrustCommand::Status { trust_store } => {
            serde_json::to_value(TrustStore::open_existing(trust_store)?.status()?)?
        }
        TrustCommand::ObserveCheckpoint { authority, proof } => {
            let mut bytes = Vec::new();
            File::open(proof)?
                .take(MAX_CHECKPOINT_PROOF_BYTES as u64 + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > MAX_CHECKPOINT_PROOF_BYTES {
                return Err("checkpoint proof exceeds its byte limit".into());
            }
            let proof = CheckpointAdvanceProof::decode(&bytes)?;
            let store = TrustStore::open_existing(&authority.trust_store)?;
            let guard = store.guard()?;
            check_root(&authority, &guard)?;
            let pin = guard.pin(authority.project, authority.domain)?;
            let advance = proof.verify(&pin)?;
            let next = guard.advance(&advance)?;
            json!({"pin":next,"independent_policy_floor_enforced":true,"shared_freshness":false})
        }
        TrustCommand::Recover {
            path,
            trust_store,
            operation,
        } => {
            let store = independent_store(&trust_store, &path)?;
            let repository = Repository::open(path)?;
            serde_json::to_value(gitb_trust::repository::recover_policy_operation(
                &store,
                &repository,
                operation,
            )?)?
        }
    })
}
/// Selection is explicit and must resolve outside the supplied model repository.
pub fn independent_store(path: &Path, repository: &Path) -> Result<TrustStore> {
    let repository = repository.canonicalize()?;
    let store = path.canonicalize()?;
    if store.starts_with(&repository) {
        return Err("independent trust store must be outside the model repository".into());
    }
    Ok(TrustStore::open_existing(store)?)
}
pub fn check_root(authority: &AuthorityArgs, guard: &StoreGuard) -> Result<()> {
    let pin = guard.pin(authority.project, authority.domain)?;
    if pin.root() != authority.trusted_root {
        return Err("supplied root differs from the independently pinned root".into());
    }
    Ok(())
}
/// Learn only from a verified policy while preserving every independent floor.
pub fn observe_policy(
    guard: &StoreGuard,
    authority: &AuthorityArgs,
    policy: &PolicyState,
    extra: Option<ContentId>,
) -> Result<()> {
    check_root(authority, guard)?;
    let pin = guard.pin(authority.project, authority.domain)?;
    if extra.is_some_and(|head| {
        head != policy.head()
            && head != policy.anchor_head()
            && !policy
                .records()
                .iter()
                .any(|record| record.record.previous == head)
    }) {
        return Err(
            "additional remembered checkpoint does not occur in the presented policy chain".into(),
        );
    }
    let advance = pin.advance_verified_policy(policy)?;
    guard.advance(&advance)?;
    Ok(())
}
