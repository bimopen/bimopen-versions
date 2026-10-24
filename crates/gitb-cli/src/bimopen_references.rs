// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use clap::Args;
use gitb_bimopen::{
    references::{ReferenceLimits, ReferenceParseLimits},
    repository,
};
use gitb_core::{ContentId, Repository};
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Args)]
pub(crate) struct ReferenceArgs {
    path: PathBuf,
    revision: ContentId,
    /// Direct recognized incoming references. This does not plan a deletion.
    #[arg(long)]
    dependents_of: Option<u64>,
    #[arg(long, default_value_t = 100)]
    limit: usize,
    #[command(flatten)]
    native: crate::bimopen::NativeLimits,
    #[command(flatten)]
    budget: ReferenceBudget,
}
#[derive(Args)]
pub(crate) struct ReferenceBudget {
    #[arg(long, default_value_t = 1_000_000)]
    max_reference_elements: usize,
    #[arg(long, default_value_t = 4_000_000)]
    max_reference_edges: usize,
    #[arg(long,default_value_t=256_usize << 20)]
    max_reference_staged_bytes: usize,
    #[arg(long, default_value_t = 256)]
    max_reference_kind_bytes: usize,
    #[arg(long, default_value_t = 1000)]
    max_reference_diagnostics: usize,
    #[arg(long, default_value_t = 10_000_000)]
    max_reference_nodes: u64,
    /// Encoded navigation reads, including repeated framing of the same bytes.
    #[arg(long,default_value_t=1_u64 << 30)]
    max_reference_bytes: u64,
    #[arg(long, default_value_t = 50_000_000)]
    max_reference_work: u64,
    #[arg(long, default_value_t = 64)]
    max_reference_depth: usize,
}
impl ReferenceBudget {
    pub(crate) fn limits(&self, adapter: gitb_bimopen::AdapterLimits) -> ReferenceLimits {
        ReferenceLimits {
            adapter,
            max_elements: self.max_reference_elements,
            max_edges: self.max_reference_edges,
            max_staged_bytes: self.max_reference_staged_bytes,
            max_kind_bytes: self.max_reference_kind_bytes,
            max_diagnostics: self.max_reference_diagnostics,
            parser: ReferenceParseLimits {
                max_nodes: self.max_reference_nodes,
                max_bytes: self.max_reference_bytes,
                max_work: self.max_reference_work,
                max_depth: self.max_reference_depth,
            },
        }
    }
}
pub(crate) fn run(args: ReferenceArgs) -> Result<Value, Box<dyn std::error::Error>> {
    if args.limit > 1000 {
        return Err("reference sample limit exceeds 1000".into());
    }
    let limits = args.budget.limits(args.native.adapter());
    let repository = Repository::open(args.path)?;
    let audit = repository::audit_references(&repository, args.revision, limits)?;
    let dependents = args.dependents_of.map(|id| audit.dependents(id));
    let issues: Vec<_> = audit.issues().iter().take(args.limit).collect();
    let unsupported: Vec<_> = audit.unsupported().iter().take(args.limit).collect();
    let dependent_samples: Vec<_> = dependents.unwrap_or(&[]).iter().take(args.limit).collect();
    Ok(
        json!({"summary":audit.summary(),"issues":issues,"unsupported":unsupported,
        "issues_truncated":audit.summary().missing_targets+audit.summary().unexpected_target_kinds>issues.len(),
        "unsupported_truncated":audit.summary().unsupported_observations>unsupported.len(),
        "dependents_of":args.dependents_of.map(|id|id.to_string()),
        "dependent_count":dependents.map(<[_]>::len),"dependents":dependent_samples,
        "dependents_truncated":dependents.is_some_and(|edges|edges.len()>dependent_samples.len()),
        "read_only":true,"complete_reference_coverage":false,"semantically_validated":false}),
    )
}
