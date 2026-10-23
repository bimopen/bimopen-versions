// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Initializes only the selected store connection. It never builds, reads,
//! unlocks, creates, updates or deletes a secret entry.
use gitb_credentials::native::NativeStore;
fn main() {
    match NativeStore::new() {
        Ok(_) => println!(
            "Selected native store initialized; no secret entry accessed. Runtime protection and persistence are not qualified by this probe."
        ),
        Err(_) => println!(
            "Selected native store unavailable; no fallback selected and no secret entry accessed."
        ),
    }
}
