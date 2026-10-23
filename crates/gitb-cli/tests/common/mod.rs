// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit independent trust enrollment for isolated public-key fixtures.
use gitb_core::identity::{
    policy::TrustAnchor,
    trust::{TRUST_PROFILE, TrustEnrollment},
};
use gitb_trust::TrustStore;
use std::path::Path;
pub fn pin(path: &Path, anchors: &[TrustAnchor]) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            path.parent().unwrap(),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
    }
    let store = TrustStore::create_new(path).unwrap();
    for anchor in anchors {
        let proposed = TrustEnrollment {
            profile: TRUST_PROFILE,
            project: anchor.project(),
            domain: anchor.domain(),
            root: *anchor.root(),
        };
        store
            .bootstrap(
                &proposed,
                proposed.fingerprint(),
                proposed.digest().unwrap(),
            )
            .unwrap();
    }
}
