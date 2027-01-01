// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{
    ContentId, Error, Result,
    project_directory::{
        InventoryPackEndpoints, InventoryPackLimits, read_experimental_inventory_pack,
    },
};
use clap::Subcommand;
use serde_json::{Value, json};
use std::{
    io::{BufReader, Seek},
    path::{Path, PathBuf},
};

const MAX_PACK_BYTES: usize = 256 << 20;
const LIMITS: InventoryPackLimits = InventoryPackLimits {
    max_objects: 100_000,
    max_object_bytes: 16 << 20,
    max_total_bytes: MAX_PACK_BYTES as u64,
};

#[derive(Subcommand)]
pub(crate) enum InventoryPackCommand {
    /// Check experimental pack framing, endpoints and object IDs without importing it.
    Inspect {
        path: PathBuf,
        #[arg(long)]
        base: ContentId,
        #[arg(long)]
        head: ContentId,
    },
}

pub(crate) fn run(command: InventoryPackCommand) -> Result<Value> {
    match command {
        InventoryPackCommand::Inspect { path, base, head } => {
            inspect(&path, InventoryPackEndpoints { base, head })
        }
    }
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
