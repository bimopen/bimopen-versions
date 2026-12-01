// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicitly attached scene exports from a local format host.

use super::WebClock;
use gitb_core::{
    ContentId, Error, Repository,
    adapter::{
        NeverCancelled, OperationContext, OperationLimits,
        native::read_revision_declaration,
        scene::{SceneLimits, wire::verify_scene},
    },
};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Instant};

const MAX_FILE_COUNT: usize = 16;
const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
pub(super) struct LocalScenes(BTreeMap<ContentId, Arc<Vec<u8>>>);

impl LocalScenes {
    pub(super) fn load(
        repository: &Repository,
        paths: &[PathBuf],
    ) -> Result<Self, Box<dyn std::error::Error>> {
        if paths.len() > MAX_FILE_COUNT {
            return Err(Error::Limit("local scene file count").into());
        }
        let limits = SceneLimits {
            max_scene_bytes: MAX_FILE_BYTES,
            ..SceneLimits::default()
        };
        let mut scenes = BTreeMap::new();
        let mut remaining = MAX_TOTAL_BYTES;
        for path in paths {
            let bytes = crate::input::read_regular(
                path,
                remaining.min(MAX_FILE_BYTES),
                "local scene",
                "local scene file bytes",
            )?;
            let clock = WebClock(Instant::now());
            let mut context =
                OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled)?;
            let (descriptor, _) = verify_scene(&bytes, limits, &mut context)?;
            if descriptor.project != repository.project() {
                return Err(Error::Invalid("local scene names another project".into()).into());
            }
            let expected =
                read_revision_declaration(repository, descriptor.revision, &mut context)?
                    .map(|(declaration_id, _)| declaration_id);
            if expected != Some(descriptor.adapter_declaration) {
                return Err(Error::Invalid(
                    "local scene adapter declaration differs from revision".into(),
                )
                .into());
            }
            if scenes.contains_key(&descriptor.revision) {
                return Err(
                    Error::Invalid("multiple local scenes name the same revision".into()).into(),
                );
            }
            remaining -= bytes.len();
            scenes.insert(descriptor.revision, Arc::new(bytes));
        }
        Ok(Self(scenes))
    }

    pub(super) fn get(&self, revision: ContentId) -> Option<Arc<Vec<u8>>> {
        self.0.get(&revision).cloned()
    }
}
