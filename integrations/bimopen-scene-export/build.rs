// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use std::{env, fs, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-env-changed=BIMOPEN_PLUGIN_WIT");
    let wit = PathBuf::from(
        env::var_os("BIMOPEN_PLUGIN_WIT")
            .ok_or("set BIMOPEN_PLUGIN_WIT to the host WIT directory")?,
    )
    .canonicalize()?;
    println!("cargo:rerun-if-changed={}", wit.display());
    let output = PathBuf::from(env::var_os("OUT_DIR").ok_or("missing Cargo output directory")?);
    fs::write(
        output.join("bindings.rs"),
        format!(
            "wit_bindgen::generate!({{ path: {:?}, world: \"command-plugin\" }});",
            wit
        ),
    )?;
    Ok(())
}
