// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Manual capture from the BIMopen command world.

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

use bimopen::plugin::document;
use exports::bimopen::plugin::command::Guest;

const COMMAND: &str = "bimv-export-scene-query";
const MAGIC: &[u8; 8] = b"BIMVQ\0\x01\0";
const MAX_CAPTURE_BYTES: usize = 32 << 20;

struct SceneExport;

impl Guest for SceneExport {
    fn manifest() -> String {
        r#"{"panel":{"label":"BIMopen Versions"},"commands":[{
            "id":"bimv-export-scene-query","label":"Export Versions scene input",
            "tip":"Saves default 3D geometry and element descriptions from the open project.",
            "place":"export","ok":"Export"
        }]}"#
            .into()
    }

    fn run(id: String, _args: String) -> Result<String, String> {
        if id != COMMAND {
            return Err("Unknown BIMopen Versions command.".into());
        }
        let elements = document::query("elements", "{}")?;
        let parts = document::query("parts", "{}")?;
        let bytes = capture(&elements, &parts)?;
        document::save_file("model.bimvquery", &bytes);
        Ok("Scene input is ready to save.".into())
    }

    fn preview(_id: String, _args: String) -> String {
        "Export default 3D geometry and element descriptions from the open project.".into()
    }
}

fn capture(elements: &str, parts: &str) -> Result<Vec<u8>, String> {
    let size = 24usize
        .checked_add(elements.len())
        .and_then(|bytes| bytes.checked_add(parts.len()))
        .filter(|&bytes| bytes <= MAX_CAPTURE_BYTES)
        .ok_or("Scene input exceeds 32 MiB.")?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(size)
        .map_err(|_| "Could not allocate the scene capture.")?;
    output.extend_from_slice(MAGIC);
    output.extend_from_slice(&(elements.len() as u64).to_be_bytes());
    output.extend_from_slice(&(parts.len() as u64).to_be_bytes());
    output.extend_from_slice(elements.as_bytes());
    output.extend_from_slice(parts.as_bytes());
    Ok(output)
}

export!(SceneExport);
