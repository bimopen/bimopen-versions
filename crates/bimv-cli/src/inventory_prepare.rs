// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::inventory_browse::{BrowseClock, PATH_LIMITS, operation_limits};
use bimv_core::{
    ContentId, Error, Repository, Result, TransactionId,
    adapter::{
        NeverCancelled, OperationContext,
        codec::{decode_declaration, manifest_id},
    },
    project_directory::{
        DirectoryEntry, DirectoryTarget, InventoryPackEndpoints, ProjectArtifact, ProjectDirectory,
        write_experimental_inventory_pack,
    },
    revision::{ProjectInventoryRevision, StoredRevisionEnvelope},
};
use clap::Args;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Args)]
pub(crate) struct PrepareArgs {
    repository: PathBuf,
    output: PathBuf,
    #[arg(long)]
    base: ContentId,
    /// Stable artifact identity commitment provided by the caller.
    #[arg(long)]
    identity: ContentId,
    #[arg(long)]
    name: String,
    #[arg(long)]
    key: String,
    #[arg(long)]
    transaction: TransactionId,
    #[arg(long, default_value = "Start project inventory")]
    message: String,
}

pub(crate) fn prepare(args: PrepareArgs) -> Result<Value> {
    let repository = Repository::open(&args.repository)?;
    if !repository.supports_ref_events()?
        || repository.profile()? != bimv_core::RepositoryProfile::LocalDraft
    {
        return Err(Error::Invalid(
            "inventory preparation requires a local reference-event draft".into(),
        ));
    }
    let clock = BrowseClock(Instant::now());
    let mut context = OperationContext::new(operation_limits(), &clock, &NeverCancelled)?;
    let manifest = repository
        .value_with_limit(args.base, manifest_id(), context.remaining_metadata_bytes())?
        .ok_or_else(|| Error::Invalid("missing adapter declaration".into()))?;
    let declaration = decode_declaration(&manifest, &mut context)?;
    if declaration.project != repository.project() {
        return Err(Error::Integrity("foreign adapter declaration".into()));
    }
    let artifact = ProjectArtifact {
        identity: args.identity,
        declaration,
        record_root: repository.bounded_revision_envelope(args.base)?.root(),
    }
    .encode_native_object(&mut context)?;
    let artifact_id = ContentId::hash(&artifact);
    let entry = DirectoryEntry::new(args.name, args.key, DirectoryTarget::Artifact(artifact_id))?;
    let limits = PATH_LIMITS.directory;
    let directory = ProjectDirectory::new(vec![entry], limits.max_entries, limits.max_name_bytes)?
        .encode_native_object(limits)?;
    let root = ContentId::hash(&directory);
    let mut revision = ProjectInventoryRevision {
        project: repository.project(),
        transaction: args.transaction,
        parents: vec![args.base],
        directory_root: root,
        request: ContentId::from_bytes([0; 32]),
        message: args.message,
    };
    let mut request = b"bimv/inventory-transition-request/v1\0".to_vec();
    request.extend(StoredRevisionEnvelope::Inventory(revision.clone()).encode()?);
    revision.request = ContentId::hash(&request);
    let revision = StoredRevisionEnvelope::Inventory(revision).encode()?;
    let head = ContentId::hash(&revision);
    let mut frames = [
        (head, revision.as_slice()),
        (root, directory.as_slice()),
        (artifact_id, artifact.as_slice()),
    ];
    frames.sort_unstable_by_key(|frame| frame.0);
    let parent = args
        .output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !fs::symlink_metadata(parent)?.is_dir() {
        return Err(Error::Invalid(
            "inventory pack requires a real parent directory".into(),
        ));
    }
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut output = BufWriter::new(temporary.as_file_mut());
        write_experimental_inventory_pack(
            &mut output,
            InventoryPackEndpoints {
                base: args.base,
                head,
            },
            &frames,
            crate::inventory_pack::LIMITS,
        )?;
        output.flush()?;
    }
    temporary.as_file().sync_all()?;
    let pack_bytes = temporary.as_file().metadata()?.len();
    temporary
        .persist_noclobber(&args.output)
        .map_err(|error| error.error)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(
        json!({"base": args.base, "head": head, "directory": root, "artifact": artifact_id,
              "identity": args.identity, "pack_bytes": pack_bytes, "published": false}),
    )
}
