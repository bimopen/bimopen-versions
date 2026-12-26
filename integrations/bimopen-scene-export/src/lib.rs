// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Manual capture from the BIMopen command world.

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

use bimopen::plugin::document;
use exports::bimopen::plugin::command::Guest;
use serde_json::{Value, json};

const COMMAND: &str = "bimv-export-scene-query";
const MAGIC: &[u8; 8] = b"BIMVQ\0\x02\0";
const MAX_CAPTURE_BYTES: usize = 32 << 20;

struct SceneExport;

impl Guest for SceneExport {
    fn manifest() -> String {
        r#"{"panel":{"label":"BIMopen Versions"},"commands":[{
            "id":"bimv-export-scene-query","label":"Export Versions scene input",
            "tip":"Saves 3D geometry and element descriptions from the open project.",
            "place":"export","ok":"Export","dialog":[
                {"key":"view","label":"3D view","kind":"choice","choices_from":true,"default":null}
            ]
        }]}"#
            .into()
    }

    fn run(id: String, args: String) -> Result<String, String> {
        if id != COMMAND {
            return Err("Unknown BIMopen Versions command.".into());
        }
        let args: Value = serde_json::from_str(&args).map_err(|error| error.to_string())?;
        let view = match &args["view"] {
            Value::Null => None,
            value => Some(value.as_u64().ok_or("Invalid 3D view ID.")?),
        };
        let scope = match view {
            Some(id) => view_choices()?
                .into_iter()
                .find(|choice| choice["value"] == id)
                .and_then(|choice| choice["label"].as_str().map(str::to_owned))
                .ok_or("The selected 3D view is no longer available.")?,
            None => "BIMopen default 3D".into(),
        };
        let elements = document::query("elements", "{}")?;
        let parts = document::query("parts", &json!({ "view": view }).to_string())?;
        let bytes = capture(&scope, &elements, &parts)?;
        let name = match view {
            Some(id) => format!("model-view-{id}.bimvquery"),
            None => "model.bimvquery".into(),
        };
        document::save_file(&name, &bytes);
        Ok("Scene input is ready to save.".into())
    }

    fn preview(_id: String, args: String) -> String {
        if serde_json::from_str::<Value>(&args).is_ok_and(|args| args["choices"] == "view") {
            return match view_choices() {
                Ok(choices) => json!(choices).to_string(),
                Err(_) => json!([default_view_choice()]).to_string(),
            };
        }
        "Export geometry and element descriptions from the open project.".into()
    }
}

fn default_view_choice() -> Value {
    json!({ "value": null, "label": "Default 3D" })
}

fn view_choices() -> Result<Vec<Value>, String> {
    let views = document::query("views", "{}")?;
    let views: Vec<Value> = serde_json::from_str(&views).map_err(|error| error.to_string())?;
    let mut choices = vec![default_view_choice()];
    for view in views {
        if view["kind"] == "View3D"
            && let (Some(id), Some(name)) = (view["id"].as_u64(), view["name"].as_str())
        {
            choices.push(json!({ "value": id, "label": name }));
        }
    }
    Ok(choices)
}

fn capture(scope: &str, elements: &str, parts: &str) -> Result<Vec<u8>, String> {
    if scope.trim().is_empty() || scope.len() > 200 || scope.chars().any(char::is_control) {
        return Err("The 3D view name must contain 1 to 200 printable bytes.".into());
    }
    let size = 26usize
        .checked_add(scope.len())
        .and_then(|bytes| bytes.checked_add(elements.len()))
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
    output.extend_from_slice(&(scope.len() as u16).to_be_bytes());
    output.extend_from_slice(scope.as_bytes());
    output.extend_from_slice(elements.as_bytes());
    output.extend_from_slice(parts.as_bytes());
    Ok(output)
}

export!(SceneExport);
