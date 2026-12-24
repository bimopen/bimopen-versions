// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit profile-4 edited integration and bounded, read-only reference impact.
use crate::bimopen::{IntegrationChoice, IntegrationCommand};
use bimv_bimopen::{
    AdapterLimits, NativeSnapshot, RecordKey, merge, repository,
    resolution::{RecordResolution, RecordResolutionChoice},
    workflow::{self, edited},
};
use bimv_core::{ContentId, Repository};
use serde_json::{Value, json};
use std::{collections::BTreeMap, mem::size_of, path::PathBuf};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(crate) fn resolution_summary(value: &RecordResolution) -> Value {
    let choice = match &value.choice {
        RecordResolutionChoice::Edited { key, raw } => {
            json!({"edited":{"key":key,"raw_bytes":raw.len(),"content":ContentId::hash(raw)}})
        }
        choice => json!(choice),
    };
    json!({"conflict":value.conflict,"choice":choice})
}
fn input_choice(
    choice: IntegrationChoice,
    key: Option<PathBuf>,
    raw: Option<PathBuf>,
    limits: edited::EditedIntegrationLimits,
) -> Result<RecordResolutionChoice> {
    if matches!(choice, IntegrationChoice::Edited) {
        let key_path = key.ok_or("edited choice requires --record-key-json")?;
        let raw_path = raw.ok_or("edited choice requires --raw-file")?;
        let key_cap = limits
            .session
            .adapter
            .max_key_bytes
            .checked_mul(6)
            .and_then(|n| n.checked_add(128))
            .ok_or("edited key limit overflow")?;
        let key_bytes = crate::rebase::read_input(&key_path, key_cap)?;
        let key: RecordKey =
            serde_json::from_slice(&key_bytes).map_err(|_| "invalid edited RecordKey JSON")?;
        let cap = limits
            .session
            .adapter
            .max_record_bytes
            .min(limits.max_decision_bytes)
            .min(limits.max_owned_bytes);
        let raw = crate::rebase::read_input(&raw_path, cap)?;
        Ok(RecordResolutionChoice::Edited { key, raw })
    } else {
        if key.is_some() || raw.is_some() {
            return Err("record inputs require --choice edited".into());
        }
        Ok(match choice {
            IntegrationChoice::Base => RecordResolutionChoice::Base,
            IntegrationChoice::Ours => RecordResolutionChoice::Ours,
            IntegrationChoice::Theirs => RecordResolutionChoice::Theirs,
            IntegrationChoice::Delete => RecordResolutionChoice::Delete,
            IntegrationChoice::Edited => unreachable!("handled above"),
        })
    }
}
/// Recompute a full snapshot candidate for diagnostics. Neither a public plan
/// nor this snapshot can be handed back to the private publication boundary.
fn impact_candidate(
    repository: &Repository,
    report: &edited::EditedIntegrationInspection,
    limits: AdapterLimits,
    max_owned: usize,
) -> Result<(NativeSnapshot, NativeSnapshot)> {
    if !report.candidate_available {
        return Err("impact requires a complete structurally valid candidate".into());
    }
    materialize_impact(
        repository,
        [
            report.metadata.base,
            report.metadata.ours,
            report.metadata.theirs,
        ],
        &report.plan.conflicts,
        &report.resolutions,
        limits,
        max_owned,
    )
}
pub(crate) fn materialize_impact(
    repository: &Repository,
    endpoints: [ContentId; 3],
    delta_conflicts: &[merge::MergeConflict],
    resolutions: &[RecordResolution],
    limits: AdapterLimits,
    max_owned: usize,
) -> Result<(NativeSnapshot, NativeSnapshot)> {
    if resolutions.len() != delta_conflicts.len() {
        return Err("impact requires all conflict resolutions".into());
    }
    let base = repository::load_snapshot(repository, endpoints[0], limits)?;
    let ours = repository::load_snapshot(repository, endpoints[1], limits)?;
    let theirs = repository::load_snapshot(repository, endpoints[2], limits)?;
    let plan = merge::plan_three_way(&base, &ours, &theirs, limits)?;
    if plan.conflicts.len() != delta_conflicts.len() {
        return Err("impact classifier disagreement".into());
    }
    let mut used = resolutions
        .len()
        .checked_mul(
            size_of::<RecordResolution>()
                + size_of::<(ContentId, &RecordResolutionChoice)>()
                + size_of::<(&merge::MergeKey, &merge::MergeConflict)>(),
        )
        .ok_or("impact choice bytes")?;
    if used > max_owned {
        return Err("impact choice bytes exceed allowance".into());
    }
    let conflicts: BTreeMap<_, _> = delta_conflicts.iter().map(|v| (&v.key, v)).collect();
    let choices: BTreeMap<_, _> = resolutions
        .iter()
        .map(|v| (v.conflict, &v.choice))
        .collect();
    let mut mapped = Vec::new();
    mapped.try_reserve_exact(plan.conflicts.len())?;
    for conflict in &plan.conflicts {
        let other = conflicts
            .get(&conflict.key)
            .ok_or("impact classifier key disagreement")?;
        if (
            conflict.kind,
            &conflict.base,
            &conflict.ours,
            &conflict.theirs,
        ) != (other.kind, &other.base, &other.ours, &other.theirs)
        {
            return Err("impact alternatives disagree".into());
        }
        let choice = *choices.get(&other.id).ok_or("missing impact resolution")?;
        used = used
            .checked_add(choice.owned_bytes()?)
            .ok_or("impact choice bytes")?;
        if used > max_owned {
            return Err("impact choice bytes exceed allowance".into());
        }
        mapped.push(RecordResolution {
            conflict: conflict.id,
            choice: choice.clone(),
        });
    }
    let candidate = merge::apply_record_resolutions(&base, &ours, &theirs, &mapped, limits)?;
    Ok((ours, candidate))
}
pub(crate) fn run(command: IntegrationCommand) -> Result<Value> {
    Ok(match command {
        IntegrationCommand::Start {
            path,
            workspace,
            target,
            base,
            ours,
            theirs,
            expected_target_head,
            transaction,
            limits,
        } => {
            let repository = Repository::open(path)?;
            let request = workflow::StartIntegration {
                workspace: workspace.clone(),
                target,
                base,
                ours,
                theirs,
                expected_target_head,
                transaction,
            };
            let receipt = edited::start_edited_integration(&repository, &request, limits.edited())?;
            json!({"workspace":workspace,"receipt":receipt,"target_advanced":false,"semantically_validated":false,"integration_profile":4})
        }
        IntegrationCommand::Inspect {
            path,
            workspace,
            limit,
            limits,
        } => {
            if limit > 1000 {
                return Err("integration sample limit must not exceed 1000".into());
            }
            let repository = Repository::open(path)?;
            let mut report =
                edited::inspect_edited_integration(&repository, &workspace, limits.edited())?;
            let conflicts = report.plan.conflicts.len();
            let resolutions = report.resolutions.len();
            let summaries: Vec<_> = report
                .resolutions
                .iter()
                .take(limit)
                .map(resolution_summary)
                .collect();
            report.plan.conflicts.truncate(limit);
            report.resolutions.clear();
            let mut inspection = serde_json::to_value(report)?;
            inspection["resolutions"] = json!(summaries);
            json!({"inspection":inspection,"conflict_count":conflicts,"resolution_count":resolutions,"conflicts_truncated":conflicts>limit,"resolutions_truncated":resolutions>limit,"integration_profile":4,"raw_payloads_included":false})
        }
        IntegrationCommand::Resolve {
            path,
            workspace,
            expected_head,
            conflict,
            choice,
            record_key_json,
            raw_file,
            transaction,
            limits,
        } => {
            let limits = limits.edited();
            let choice = input_choice(choice, record_key_json, raw_file, limits)?;
            let repository = Repository::open(path)?;
            let request = edited::ResolveEditedIntegration {
                workspace: workspace.clone(),
                expected_head,
                conflict,
                choice,
                transaction,
            };
            let receipt = edited::resolve_edited_integration(&repository, &request, limits)?;
            json!({"workspace":workspace,"receipt":receipt,"target_advanced":false,"semantically_validated":false,"integration_profile":4})
        }
        IntegrationCommand::Finalize {
            path,
            workspace,
            expected_head,
            transaction,
            allow_unvalidated,
            message,
            limits,
            parent_closure,
        } => {
            let mut configured = limits.edited();
            configured.parents = parent_closure.apply(limits.dag()).parents;
            let repository = Repository::open(path)?;
            let request = workflow::FinalizeIntegration {
                workspace,
                expected_head,
                transaction,
                allow_unvalidated,
                message,
            };
            let receipt = edited::finalize_edited_integration(&repository, &request, configured)?;
            json!({"integration":receipt,"attribution":"unattributed-draft","validation":"native-envelope-only","integration_profile":4})
        }
        IntegrationCommand::Impact {
            path,
            workspace,
            dependents_of,
            limit,
            max_report_bytes,
            limits,
            references,
        } => {
            if limit > 1000 {
                return Err("impact sample limit must not exceed 1000".into());
            }
            let configured = limits.edited();
            let repository = Repository::open(path)?;
            let report = edited::inspect_edited_integration(&repository, &workspace, configured)?;
            let (before, candidate) = impact_candidate(
                &repository,
                &report,
                configured.session.adapter,
                configured.max_owned_bytes,
            )?;
            let impact = bimv_bimopen::impact::inspect(
                &before,
                &candidate,
                &[dependents_of],
                bimv_bimopen::impact::ImpactLimits {
                    references: references.limits(configured.session.adapter),
                    max_targets: 1,
                    max_samples: limit,
                    max_output_bytes: max_report_bytes,
                },
            )?;
            json!({"workspace":workspace,"workspace_head":report.workspace_head,"plan":report.plan.id,"base":report.metadata.base,"ours":report.metadata.ours,"theirs":report.metadata.theirs,"impact":impact,"read_only":true,"integration_profile":4,"semantically_validated":false,"complete_reference_coverage":false,"execution":"complete-snapshot diagnostics; not incremental or publication evidence"})
        }
    })
}
