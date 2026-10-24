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
    /// Explicit native replay adapter; profile 2 permits edited whole records.
    #[arg(long, default_value_t = 1)]
    adapter_profile: u16,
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
    fn edited_limits(&self) -> gitb_bimopen::rebase_edited::NativeRebaseLimits {
        let base = self.limits();
        gitb_bimopen::rebase_edited::NativeRebaseLimits {
            session: base.session,
            preview: base.preview,
            maintenance: base.maintenance,
            max_decision_choices: base.max_decision_choices,
            max_decision_bytes: base.max_decision_bytes,
        }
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
    /// Full-scan recognized-reference consequences of a resolved adapter-2 step.
    Impact {
        #[command(flatten)]
        workspace: NativeWorkspace,
        #[arg(long)]
        dependents_of: u64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long, default_value_t = 4_usize << 20)]
        max_report_bytes: usize,
        #[command(flatten)]
        references: crate::bimopen_references::ReferenceBudget,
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

struct EditedChoiceSeed {
    available: bool,
}
impl<'de> DeserializeSeed<'de> for EditedChoiceSeed {
    type Value = gitb_bimopen::resolution::RecordResolution;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        if !self.available {
            return Err(de::Error::custom("native resolution count exceeds limit"));
        }
        Self::Value::deserialize(deserializer)
    }
}
struct EditedChoicesSeed {
    maximum: usize,
    max_bytes: usize,
}
impl<'de> DeserializeSeed<'de> for EditedChoicesSeed {
    type Value = Vec<gitb_bimopen::resolution::RecordResolution>;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for EditedChoicesSeed {
    type Value = Vec<gitb_bimopen::resolution::RecordResolution>;
    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a bounded array of edited native choices")
    }
    fn visit_seq<A: SeqAccess<'de>>(
        self,
        mut sequence: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut out = Vec::new();
        let mut used = 0usize;
        while let Some(choice) = sequence.next_element_seed(EditedChoiceSeed {
            available: out.len() < self.maximum,
        })? {
            used = used
                .checked_add(std::mem::size_of_val(&choice))
                .and_then(|v| {
                    choice
                        .choice
                        .owned_bytes()
                        .ok()
                        .and_then(|n| v.checked_add(n))
                })
                .ok_or_else(|| de::Error::custom("edited native choice bytes"))?;
            if used > self.max_bytes {
                return Err(de::Error::custom("edited native choice bytes"));
            }
            out.try_reserve(1)
                .map_err(|_| de::Error::custom("native resolution allocation"))?;
            out.push(choice);
        }
        Ok(out)
    }
}
fn decode_edited_choices(
    bytes: &[u8],
    maximum: usize,
    max_bytes: usize,
) -> serde_json::Result<Vec<gitb_bimopen::resolution::RecordResolution>> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let choices = EditedChoicesSeed { maximum, max_bytes }.deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(choices)
}
fn run_edited(command: NativeRebaseCommand) -> Result<Value> {
    use gitb_bimopen::rebase_edited::NativeRebaseSession;
    Ok(match command {
        NativeRebaseCommand::Inspect {
            workspace: w,
            limit,
        } => {
            if limit > 1000 {
                return Err("native conflict sample limit exceeds 1000".into());
            }
            let repository = Repository::open(&w.path)?;
            let session =
                NativeRebaseSession::open(&repository, w.genesis, w.checkpoint, w.edited_limits())?;
            let step = session.prepare_step(w.checkpoint)?;
            let choices = session.retained_choices(&step)?;
            let selected = choices.as_ref().map(|v| v.resolutions()).unwrap_or(&[]);
            let plan = step.plan();
            json!({"checkpoint":w.checkpoint,"context":step.context(),"plan":plan.id,"adapter_profile":2,
                "conflict_count":plan.conflicts.len(),"conflicts":plan.conflicts.iter().take(limit).collect::<Vec<_>>(),"conflicts_truncated":plan.conflicts.len()>limit,
                "decision_recorded":choices.is_some(),"resolution_count":selected.len(),"resolutions":selected.iter().take(limit).map(crate::bimopen_edited::resolution_summary).collect::<Vec<_>>(),"resolutions_truncated":selected.len()>limit,
                "unresolved":plan.conflicts.len()-selected.len(),"automatic_changes":plan.automatic_changes,"preview_work":step.work(),"raw_payloads_included":false,
                "validation":"native-envelope-and-placement-only","semantically_validated":false,"verified_user_identity":false})
        }
        NativeRebaseCommand::Decide {
            workspace: w,
            resolutions_json,
            transaction,
        } => {
            let bytes = crate::rebase::read_input(&resolutions_json, MAX_CHOICES_JSON)?;
            let resolutions =
                decode_edited_choices(&bytes, w.max_decision_choices, w.max_decision_payload_bytes)
                    .map_err(|_| "invalid edited native resolution JSON")?;
            let repository = Repository::open(&w.path)?;
            let session =
                NativeRebaseSession::open(&repository, w.genesis, w.checkpoint, w.edited_limits())?;
            let step = session.prepare_step(w.checkpoint)?;
            let receipt = session.record_decision(&step, &resolutions, transaction)?;
            json!({"checkpoint":receipt.revision,"receipt":receipt,"resolution_count":resolutions.len(),"candidate_advanced":false,"adapter_profile":2,"semantically_validated":false,"verified_user_identity":false})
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
            let mut repository = Repository::open(&w.path)?;
            cpu.configure(&mut repository);
            let mut session =
                NativeRebaseSession::open(&repository, w.genesis, w.checkpoint, w.edited_limits())?;
            let outcome = session.complete_step(
                w.checkpoint,
                model_transaction,
                completion_transaction,
                message,
                allow_unvalidated,
            )?;
            json!({"replay":outcome,"adapter_profile":2,"attribution":"unattributed-draft","verified_user_identity":false,"shared_admission":false})
        }
        NativeRebaseCommand::Impact {
            workspace: w,
            dependents_of,
            limit,
            max_report_bytes,
            references,
        } => {
            if limit > 1000 {
                return Err("impact sample limit must not exceed 1000".into());
            }
            let limits = w.edited_limits();
            let repository = Repository::open(&w.path)?;
            let session = NativeRebaseSession::open(&repository, w.genesis, w.checkpoint, limits)?;
            let step = session.prepare_step(w.checkpoint)?;
            let choices = session.retained_choices(&step)?;
            let selected = choices.as_ref().map(|v| v.resolutions()).unwrap_or(&[]);
            let context = step.context();
            let (before, candidate) = crate::bimopen_edited::materialize_impact(
                &repository,
                [
                    context.original_parent,
                    context.mapped_parent,
                    context.original,
                ],
                &step.plan().conflicts,
                selected,
                limits.session.adapter,
                limits.preview.max_candidate_bytes,
            )?;
            let impact = gitb_bimopen::impact::inspect(
                &before,
                &candidate,
                &[dependents_of],
                gitb_bimopen::impact::ImpactLimits {
                    references: references.limits(limits.session.adapter),
                    max_targets: 1,
                    max_samples: limit,
                    max_output_bytes: max_report_bytes,
                },
            )?;
            json!({"checkpoint":w.checkpoint,"context":context,"plan":step.plan().id,"impact":impact,"read_only":true,"adapter_profile":2,"semantically_validated":false,"complete_reference_coverage":false,"execution":"complete-snapshot diagnostics; not incremental or publication evidence"})
        }
    })
}

pub(crate) fn run(command: NativeRebaseCommand) -> Result<Value> {
    let profile = match &command {
        NativeRebaseCommand::Inspect { workspace, .. }
        | NativeRebaseCommand::Decide { workspace, .. }
        | NativeRebaseCommand::Apply { workspace, .. }
        | NativeRebaseCommand::Impact { workspace, .. } => workspace.adapter_profile,
    };
    if profile == 2 {
        return run_edited(command);
    }
    if profile != 1 {
        return Err("unsupported native replay adapter profile".into());
    }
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
        NativeRebaseCommand::Impact { .. } => {
            return Err("impact requires --adapter-profile 2".into());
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

    #[test]
    fn edited_json_count_precedes_parsing_and_owned_bytes_have_exact_boundary() {
        let error = decode_edited_choices(b"[{not valid JSON}]", 0, 0).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("native resolution count exceeds limit")
        );
        let text = format!(
            r#"[{{"conflict":"{}","choice":{{"edited":{{"key":{{"type":"18446744073709551615"}},"raw":[1,128]}}}}}}]"#,
            "01".repeat(32)
        );
        let exact = std::mem::size_of::<gitb_bimopen::resolution::RecordResolution>() + 2;
        let decoded = decode_edited_choices(text.as_bytes(), 1, exact).unwrap();
        assert_eq!(decoded.len(), 1);
        assert!(
            matches!(&decoded[0].choice, gitb_bimopen::resolution::RecordResolutionChoice::Edited { key: gitb_bimopen::RecordKey::Type(u64::MAX), raw } if raw == &[1,128])
        );
        assert!(decode_edited_choices(text.as_bytes(), 1, exact - 1).is_err());
        assert!(decode_edited_choices(format!("{text} []").as_bytes(), 1, exact).is_err());
    }

    #[test]
    fn edited_json_rejects_unknown_duplicate_and_nonbyte_payloads() {
        let cid = "01".repeat(32);
        for value in [
            format!(
                r#"[{{"conflict":"{cid}","choice":{{"edited":{{"key":{{"element":"5"}},"raw":[],"extra":true}}}}}}]"#
            ),
            format!(
                r#"[{{"conflict":"{cid}","choice":{{"edited":{{"key":{{"element":"5"}},"raw":[],"raw":[1]}}}}}}]"#
            ),
            format!(
                r#"[{{"conflict":"{cid}","choice":{{"edited":{{"key":{{"element":"5"}},"raw":[256]}}}}}}]"#
            ),
            format!(
                r#"[{{"conflict":"{cid}","choice":{{"edited":{{"key":{{"element":"5"}},"raw":[-1]}}}}}}]"#
            ),
            format!(
                r#"[{{"conflict":"{cid}","choice":{{"edited":{{"key":{{"element":5}},"raw":[]}}}}}}]"#
            ),
        ] {
            assert!(decode_edited_choices(value.as_bytes(), 1, 4096).is_err());
        }
    }
}
