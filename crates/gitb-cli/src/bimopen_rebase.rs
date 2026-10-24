// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native-record replay for an already started guarded LinearSource operation.
use clap::{Args, Subcommand};
use gitb_bimopen::{
    merge::{MergeResolution, ResolutionChoice},
    rebase::{NativeRebaseLimits, NativeRebaseSession},
};
use gitb_core::{ContentId, Repository, TransactionId};
use serde::{
    Deserialize,
    de::{self, DeserializeSeed, SeqAccess, Visitor},
};
use serde_json::{Value, json};
use std::{fmt, path::PathBuf};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_CHOICES_JSON: usize = 4 << 20;

#[derive(Args)]
pub(crate) struct NativeWorkspace {
    path: PathBuf,
    #[arg(long)]
    genesis: ContentId,
    /// Exact immutable pre-operation checkpoint, retained for retries.
    #[arg(long)]
    checkpoint: ContentId,
    #[command(flatten)]
    native: crate::bimopen::NativeLimits,
    #[command(flatten)]
    maintenance: crate::MaintenanceArgs,
    #[arg(long, default_value_t = 10_000)]
    max_decision_choices: usize,
    #[arg(long, default_value_t = 1 << 20)]
    max_decision_payload_bytes: usize,
}
impl NativeWorkspace {
    fn limits(&self) -> NativeRebaseLimits {
        let mut limits = NativeRebaseLimits::default();
        limits.session.adapter = self.native.adapter();
        limits.maintenance = self.maintenance.limits();
        limits.max_decision_choices = self.max_decision_choices;
        limits.max_decision_bytes = self.max_decision_payload_bytes;
        limits
    }
}

#[derive(Subcommand)]
pub(crate) enum NativeRebaseCommand {
    /// Rebuild the exact clean native preview. Does not return record payloads.
    Inspect {
        #[command(flatten)]
        workspace: NativeWorkspace,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Replace the step's choices using strict JSON [{conflict,choice},...].
    /// An empty array records automatic replay; partial choices remain unresolved.
    Decide {
        #[command(flatten)]
        workspace: NativeWorkspace,
        #[arg(long)]
        resolutions_json: PathBuf,
        #[arg(long)]
        transaction: TransactionId,
    },
    /// Rebuild retained choices and atomically Apply or prove an empty Skip.
    Apply {
        #[command(flatten)]
        workspace: NativeWorkspace,
        #[arg(long)]
        model_transaction: TransactionId,
        #[arg(long)]
        completion_transaction: TransactionId,
        #[arg(long, default_value = "Replay BIMopen native records")]
        message: String,
        /// Accept envelope/placement checks without qualified model validation.
        #[arg(long)]
        allow_unvalidated: bool,
        #[command(flatten)]
        cpu: crate::CpuArgs,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputChoice {
    conflict: ContentId,
    choice: ResolutionChoice,
}
/// The sequence checks an available slot before asking serde to deserialize
/// its next choice. A refused extra element cannot allocate a choice or grow
/// the output vector, even if it contains malformed or unknown fields.
struct ChoiceSeed {
    available: bool,
}
impl<'de> DeserializeSeed<'de> for ChoiceSeed {
    type Value = InputChoice;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        if !self.available {
            return Err(de::Error::custom("native resolution count exceeds limit"));
        }
        InputChoice::deserialize(deserializer)
    }
}
struct ChoicesSeed {
    maximum: usize,
}
impl<'de> DeserializeSeed<'de> for ChoicesSeed {
    type Value = Vec<MergeResolution>;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for ChoicesSeed {
    type Value = Vec<MergeResolution>;
    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a bounded array of native conflict choices")
    }
    fn visit_seq<A: SeqAccess<'de>>(
        self,
        mut sequence: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut choices = Vec::new();
        while let Some(input) = sequence.next_element_seed(ChoiceSeed {
            available: choices.len() < self.maximum,
        })? {
            choices
                .try_reserve(1)
                .map_err(|_| de::Error::custom("native resolution allocation"))?;
            choices.push(MergeResolution {
                conflict: input.conflict,
                choice: input.choice,
            });
        }
        Ok(choices)
    }
}
fn decode_choices(bytes: &[u8], maximum: usize) -> serde_json::Result<Vec<MergeResolution>> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let choices = ChoicesSeed { maximum }.deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(choices)
}
fn choices(path: PathBuf, max_choices: usize) -> Result<Vec<MergeResolution>> {
    let bytes = crate::rebase::read_input(&path, MAX_CHOICES_JSON)?;
    decode_choices(&bytes, max_choices).map_err(|_| "invalid native resolution JSON".into())
}

pub(crate) fn run(command: NativeRebaseCommand) -> Result<Value> {
    Ok(match command {
        NativeRebaseCommand::Inspect {
            workspace: w,
            limit,
        } => {
            if limit > 1000 {
                return Err("native conflict sample limit exceeds 1000".into());
            }
            let repo = Repository::open(&w.path)?;
            let session = NativeRebaseSession::open(&repo, w.genesis, w.checkpoint, w.limits())?;
            let step = session.prepare_step(w.checkpoint)?;
            let choices = session.retained_choices(&step)?;
            let plan = step.plan();
            let selected = choices.as_ref().map(|c| c.resolutions()).unwrap_or(&[]);
            json!({"checkpoint":w.checkpoint,"context":step.context(),"plan":plan.id,
                "conflict_count":plan.conflicts.len(),
                "conflicts":plan.conflicts.iter().take(limit).collect::<Vec<_>>(),
                "conflicts_truncated":plan.conflicts.len()>limit,
                "decision_recorded":choices.is_some(),"resolution_count":selected.len(),
                "resolutions":selected.iter().take(limit).collect::<Vec<_>>(),
                "resolutions_truncated":selected.len()>limit,
                "unresolved":plan.conflicts.len()-selected.len(),
                "automatic_changes":plan.automatic_changes,"preview_work":step.work(),
                "validation":"native-envelope-and-placement-only",
                "semantically_validated":false,"verified_user_identity":false})
        }
        NativeRebaseCommand::Decide {
            workspace: w,
            resolutions_json,
            transaction,
        } => {
            let resolutions = choices(resolutions_json, w.max_decision_choices)?;
            let repo = Repository::open(&w.path)?;
            let session = NativeRebaseSession::open(&repo, w.genesis, w.checkpoint, w.limits())?;
            let step = session.prepare_step(w.checkpoint)?;
            let receipt = session.record_decision(&step, &resolutions, transaction)?;
            json!({"checkpoint":receipt.revision,"receipt":receipt,
                "resolution_count":resolutions.len(),"candidate_advanced":false,
                "semantically_validated":false,"verified_user_identity":false})
        }
        NativeRebaseCommand::Apply {
            workspace: w,
            model_transaction,
            completion_transaction,
            message,
            allow_unvalidated,
            cpu,
        } => {
            if !allow_unvalidated {
                return Err("native replay requires --allow-unvalidated".into());
            }
            let mut repo = Repository::open(&w.path)?;
            cpu.configure(&mut repo);
            let mut session =
                NativeRebaseSession::open(&repo, w.genesis, w.checkpoint, w.limits())?;
            let outcome = session.complete_step(
                w.checkpoint,
                model_transaction,
                completion_transaction,
                message,
                allow_unvalidated,
            )?;
            json!({"replay":outcome,"attribution":"unattributed-draft",
                "verified_user_identity":false,"shared_admission":false})
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_choice() -> String {
        format!(r#"{{"conflict":"{}","choice":"theirs"}}"#, "01".repeat(32))
    }

    #[test]
    fn count_caps_precede_deserialization_of_each_extra_choice() {
        assert!(decode_choices(b"[]", 0).unwrap().is_empty());
        // An invalid first choice is refused by the zero count allowance before
        // serde attempts to read its object fields.
        let error = decode_choices(b"[{not valid JSON}]", 0).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("native resolution count exceeds limit")
        );
        let one = one_choice();
        let choices = decode_choices(format!("[{one}]").as_bytes(), 1).unwrap();
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].choice, ResolutionChoice::Theirs);
        let extra = format!("[{one},{{not valid JSON}}]");
        let error = decode_choices(extra.as_bytes(), 1).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("native resolution count exceeds limit")
        );
    }

    #[test]
    fn strict_choices_refuse_unknown_fields_invalid_values_and_trailing_input() {
        let one = one_choice();
        for input in [
            format!("[{one}] []"),
            format!(
                r#"[{{"conflict":"{}","choice":"theirs","extra":true}}]"#,
                "01".repeat(32)
            ),
            format!(
                r#"[{{"conflict":"{}","choice":"unsupported"}}]"#,
                "01".repeat(32)
            ),
            r#"[{"conflict":"invalid","choice":"theirs"}]"#.into(),
            format!(
                r#"[{{"conflict":"{}","choice":"theirs","choice":"ours"}}]"#,
                "01".repeat(32)
            ),
            "null".into(),
        ] {
            assert!(decode_choices(input.as_bytes(), 1).is_err());
        }
    }
}
