// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{
    ContentId, Error, MaintenanceLimits, Repository, Result,
    project_directory::{
        InventoryPackEndpoints, InventoryPackLimits, StagedInventoryPack,
        read_experimental_inventory_pack,
    },
};
use clap::Subcommand;
use serde_json::{Value, json};
use std::{
    io::{BufReader, Seek},
    path::{Path, PathBuf},
};

const MAX_PACK_BYTES: usize = 256 << 20;
pub(crate) const LIMITS: InventoryPackLimits = InventoryPackLimits {
    max_objects: 100_000,
    max_object_bytes: 16 << 20,
    max_total_bytes: MAX_PACK_BYTES as u64,
};

#[derive(Subcommand)]
pub(crate) enum InventoryPackCommand {
    /// Prepare a structural three-way merge or report unresolved paths.
    Merge(crate::inventory_merge::MergeArgs),
    /// Retain a peer revision on a separate received branch.
    Receive {
        repository: PathBuf,
        pack: PathBuf,
        #[arg(long)]
        base: ContentId,
        #[arg(long)]
        head: ContentId,
        /// Retain a contiguous linear range of inventory advances.
        #[arg(long)]
        range: bool,
        #[command(flatten)]
        maintenance: crate::MaintenanceArgs,
    },
    /// Export an exact inventory advance or an explicitly selected linear range.
    Export(crate::inventory_export::InventoryExportArgs),
    /// Prepare one inventory revision from multiple file changes.
    Batch(crate::inventory_batch::InventoryBatchArgs),
    /// Prepare an opaque file insertion or exact descriptor update.
    File(crate::inventory_file::InventoryFileArgs),
    /// Prepare a first inventory pack reusing the existing model records.
    Prepare(crate::inventory_prepare::PrepareArgs),
    /// Prepare a compact artifact rename pack without moving a branch.
    Rename(crate::inventory_rename::InventoryRenameArgs),
    /// Prepare a pack removing one exact artifact without advancing the branch.
    Remove(crate::inventory_rename::InventoryRemoveArgs),
    /// Apply a revision to a protected local inventory branch.
    Apply(crate::inventory_apply::InventoryApplyArgs),
    /// Check experimental pack framing, endpoints and object IDs without importing it.
    Inspect {
        path: PathBuf,
        #[arg(long)]
        base: ContentId,
        #[arg(long)]
        head: ContentId,
    },
    /// Verify a native inventory pack against a local repository without publication.
    Verify {
        repository: PathBuf,
        pack: PathBuf,
        #[arg(long)]
        base: ContentId,
        #[arg(long)]
        head: ContentId,
        #[command(flatten)]
        maintenance: crate::MaintenanceArgs,
    },
    /// Publish an explicit one-time local branch transition to the inventory profile.
    Transition {
        repository: PathBuf,
        pack: PathBuf,
        branch: String,
        #[arg(long)]
        base: ContentId,
        #[arg(long)]
        head: ContentId,
        /// Confirm durable activation of the v7 inventory profile, whose ordinary repository commands are unavailable.
        #[arg(long, required = true)]
        confirm_transition: bool,
        #[command(flatten)]
        maintenance: crate::MaintenanceArgs,
    },
}

pub(crate) fn run(command: InventoryPackCommand) -> Result<Value> {
    match command {
        InventoryPackCommand::Merge(args) => crate::inventory_merge::merge(args),
        InventoryPackCommand::Receive {
            repository,
            pack,
            base,
            head,
            range,
            maintenance,
        } => {
            let limits = maintenance.limits();
            let repo = bimv_core::InventoryRepository::open(repository)?;
            let (staged, size) = stage_pack(&pack, InventoryPackEndpoints { base, head }, limits)?;
            let (branch, receipt) = if range {
                repo.receive_range(&staged, limits)?
            } else {
                repo.receive_pack(&staged, limits)?
            };
            Ok(
                json!({"project":repo.project(),"branch":branch,"base":base,"head":head,
                "pack_bytes":size,"receipt":receipt,"shared_admission":false}),
            )
        }
        InventoryPackCommand::Export(args) => crate::inventory_export::export(args),
        InventoryPackCommand::Batch(args) => crate::inventory_batch::batch(args),
        InventoryPackCommand::File(args) => crate::inventory_file::file(args),
        InventoryPackCommand::Prepare(args) => crate::inventory_prepare::prepare(args),
        InventoryPackCommand::Rename(args) => crate::inventory_rename::rename(args),
        InventoryPackCommand::Remove(args) => crate::inventory_rename::remove(args),
        InventoryPackCommand::Apply(args) => crate::inventory_apply::apply(args),
        InventoryPackCommand::Inspect { path, base, head } => {
            inspect(&path, InventoryPackEndpoints { base, head })
        }
        InventoryPackCommand::Verify {
            repository,
            pack,
            base,
            head,
            maintenance,
        } => verify(
            &repository,
            &pack,
            InventoryPackEndpoints { base, head },
            maintenance.limits(),
        ),
        InventoryPackCommand::Transition {
            repository,
            pack,
            branch,
            base,
            head,
            confirm_transition,
            maintenance,
        } => {
            if !confirm_transition {
                return Err(Error::Invalid(
                    "inventory transition requires --confirm-transition".into(),
                ));
            }
            transition(
                &repository,
                &pack,
                &branch,
                InventoryPackEndpoints { base, head },
                maintenance.limits(),
            )
        }
    }
}

pub(crate) fn stage_pack(
    path: &Path,
    endpoints: InventoryPackEndpoints,
    limits: MaintenanceLimits,
) -> Result<(StagedInventoryPack, usize)> {
    let limits = InventoryPackLimits {
        max_objects: u64::from(LIMITS.max_objects).min(limits.max_objects) as u32,
        max_object_bytes: LIMITS.max_object_bytes.min(limits.max_object_bytes),
        max_total_bytes: LIMITS.max_total_bytes.min(limits.max_bytes),
    };
    let (file, size) = crate::input::open_regular(
        path,
        limits.max_total_bytes as usize,
        "inventory pack",
        "inventory pack total bytes",
    )?;
    let mut reader = BufReader::new(file);
    let staged = StagedInventoryPack::stage(&mut reader, endpoints, limits)?;
    if reader.stream_position()? != size as u64 {
        return Err(Error::Invalid(
            "inventory pack size changed while reading".into(),
        ));
    }
    Ok((staged, size))
}

fn verify(
    repository: &Path,
    pack: &Path,
    endpoints: InventoryPackEndpoints,
    limits: MaintenanceLimits,
) -> Result<Value> {
    let repo = Repository::open(repository)?;
    let (staged, size) = stage_pack(pack, endpoints, limits)?;
    let prepared = repo.prepare_staged_native_inventory_closure(endpoints.head, &staged, limits)?;
    let report = prepared.report();
    Ok(json!({
        "project": report.project,
        "base": endpoints.base,
        "head": endpoints.head,
        "pack_bytes": size,
        "verified_objects": report.objects,
        "verified_revisions": report.revisions,
        "new_objects": prepared.staged_object_ids().len(),
        "referenced_closure_verified": true,
        "admitted": false,
    }))
}

fn transition(
    repository: &Path,
    pack: &Path,
    branch: &str,
    endpoints: InventoryPackEndpoints,
    limits: MaintenanceLimits,
) -> Result<Value> {
    let repo = Repository::open(repository)?;
    if repo.head(branch)? != Some(endpoints.base) {
        return Err(Error::HeadChanged);
    }
    let project = repo.project();
    let (staged, size) = stage_pack(pack, endpoints, limits)?;
    let receipt = repo.publish_native_inventory_transition(branch, &staged, limits)?;
    Ok(json!({
        "project": project,
        "branch": branch,
        "base": endpoints.base,
        "head": receipt.revision,
        "pack_bytes": size,
        "receipt": receipt,
        "published": true,
        "shared_admission": false,
        "repository_profile": "bimv-local-draft-project-inventory-v7",
        "requires_inventory_aware_read_only_commands": true,
    }))
}

fn inspect(path: &Path, endpoints: InventoryPackEndpoints) -> Result<Value> {
    let (file, size) = crate::input::open_regular(
        path,
        MAX_PACK_BYTES,
        "inventory pack",
        "inventory pack total bytes",
    )?;
    let mut reader = BufReader::new(file);
    let mut frames = 0u32;
    let mut object_bytes = 0u64;
    read_experimental_inventory_pack(&mut reader, endpoints, LIMITS, |_, bytes| {
        frames += 1;
        object_bytes += bytes.len() as u64;
        Ok(())
    })?;
    if reader.stream_position()? != size as u64 {
        return Err(Error::Invalid(
            "inventory pack size changed while reading".into(),
        ));
    }
    Ok(json!({
        "experimental": true,
        "base": endpoints.base,
        "head": endpoints.head,
        "frames": frames,
        "pack_bytes": size,
        "object_bytes": object_bytes,
        "framing_verified": true,
        "object_ids_verified": true,
        "referenced_closure_verified": false,
        "admitted": false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bimv_core::project_directory::write_experimental_inventory_pack;

    #[test]
    fn transition_requires_explicit_confirmation_before_opening_paths() {
        use clap::Parser;

        let base = ContentId::hash(b"base").to_string();
        let head = ContentId::hash(b"head").to_string();
        let args = [
            "bimv",
            "inventory-pack",
            "transition",
            "missing-repo",
            "missing-pack",
            "main",
            "--base",
            &base,
            "--head",
            &head,
        ];
        let error = crate::Cli::try_parse_from(args).err().unwrap();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert!(
            crate::Cli::try_parse_from(args.into_iter().chain(["--confirm-transition"])).is_ok()
        );
    }

    #[test]
    fn reports_only_validated_framing_and_rejects_different_endpoints() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("pack");
        let endpoints = InventoryPackEndpoints {
            base: ContentId::hash(b"base"),
            head: ContentId::hash(b"head"),
        };
        let payload = b"fixture object";
        let mut pack = Vec::new();
        write_experimental_inventory_pack(
            &mut pack,
            endpoints,
            &[(ContentId::hash(payload), payload)],
            LIMITS,
        )
        .unwrap();
        std::fs::write(&path, &pack).unwrap();
        use clap::Parser;
        let base = endpoints.base.to_string();
        let head = endpoints.head.to_string();
        let cli = crate::Cli::try_parse_from([
            "bimv",
            "inventory-pack",
            "inspect",
            path.to_str().unwrap(),
            "--base",
            &base,
            "--head",
            &head,
        ])
        .unwrap();
        let summary = crate::run(cli).unwrap();
        assert_eq!(summary["frames"], 1);
        assert_eq!(summary["pack_bytes"], pack.len());
        assert_eq!(summary["object_bytes"], payload.len());
        assert_eq!(summary["referenced_closure_verified"], false);
        assert_eq!(summary["admitted"], false);
        assert!(
            inspect(
                &path,
                InventoryPackEndpoints {
                    head: endpoints.base,
                    ..endpoints
                }
            )
            .is_err()
        );

        pack.push(0);
        std::fs::write(&path, &pack).unwrap();
        assert!(inspect(&path, endpoints).is_err());
    }
}
