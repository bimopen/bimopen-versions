// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable identity and signature evaluation. A successful policy check is not
//! quorum admission, proof of physical user presence, or a protected key store.
pub mod action;
pub mod crypto;
pub mod dossier;
pub mod enrollment;
pub mod policy;
pub mod trust;
