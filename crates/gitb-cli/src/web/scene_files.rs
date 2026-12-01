// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicitly attached scene exports from a local format host.

use super::WebClock;
use gitb_core::{
    ContentId, Error, Repository,
    adapter::{
        NeverCancelled, OperationContext, OperationLimits,
        native::read_revision_declaration,
        scene::{SceneDescriptor, SceneLimits, wire::verify_scene},
    },
};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const MAX_FILE_COUNT: usize = 16;
const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
pub(super) struct LocalScenes {
    temporary: BTreeMap<ContentId, Arc<Vec<u8>>>,
    archive: Option<PathBuf>,
}

impl LocalScenes {
    pub(super) fn load(repository: &Repository, paths: &[PathBuf]) -> Result<Self> {
        if paths.len() > MAX_FILE_COUNT {
            return Err(Error::Limit("local scene file count").into());
        }
        let mut scenes = BTreeMap::new();
        let mut remaining = MAX_TOTAL_BYTES;
        for path in paths {
            let bytes = crate::input::read_regular(
                path,
                remaining.min(MAX_FILE_BYTES),
                "local scene",
                "local scene file bytes",
            )?;
            let descriptor = verify(repository, &bytes)?;
            if scenes.contains_key(&descriptor.revision) {
                return Err(
                    Error::Invalid("multiple local scenes name the same revision".into()).into(),
                );
            }
            remaining -= bytes.len();
            scenes.insert(descriptor.revision, Arc::new(bytes));
        }
        Ok(Self {
            temporary: scenes,
            archive: None,
        })
    }

    pub(super) fn use_archive(mut self, root: &Path, save: bool) -> Result<Self> {
        let archive = root.join("scenes");
        if save {
            match fs::create_dir(&archive) {
                Ok(()) => {
                    #[cfg(unix)]
                    fs::File::open(root)?.sync_all()?;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        let Some(()) = check_directory(&archive)? else {
            return Ok(self);
        };
        if save {
            for (revision, bytes) in &self.temporary {
                save_scene(&archive, *revision, bytes)?;
            }
            self.temporary.clear();
        }
        self.archive = Some(archive);
        Ok(self)
    }

    pub(super) fn get(
        &self,
        repository: &Repository,
        revision: ContentId,
    ) -> Result<Option<Arc<Vec<u8>>>> {
        if let Some(bytes) = self.temporary.get(&revision).cloned() {
            return Ok(Some(bytes));
        }
        let Some(archive) = &self.archive else {
            return Ok(None);
        };
        if check_directory(archive)?.is_none() {
            return Ok(None);
        }
        let file = scene_path(archive, revision);
        let Some(bytes) = read_scene_file(&file)? else {
            return Ok(None);
        };
        if verify(repository, &bytes)?.revision != revision {
            return Err(
                Error::Integrity("saved scene revision differs from its address".into()).into(),
            );
        }
        Ok(Some(Arc::new(bytes)))
    }
}

fn verify(repository: &Repository, bytes: &[u8]) -> Result<SceneDescriptor> {
    let limits = SceneLimits {
        max_scene_bytes: MAX_FILE_BYTES,
        ..SceneLimits::default()
    };
    let clock = WebClock(Instant::now());
    let mut context = OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled)?;
    let (descriptor, _) = verify_scene(bytes, limits, &mut context)?;
    if descriptor.project != repository.project() {
        return Err(Error::Invalid("local scene names another project".into()).into());
    }
    let expected = read_revision_declaration(repository, descriptor.revision, &mut context)?
        .map(|(declaration_id, _)| declaration_id);
    if expected != Some(descriptor.adapter_declaration) {
        return Err(
            Error::Invalid("local scene adapter declaration differs from revision".into()).into(),
        );
    }
    Ok(descriptor)
}

fn check_directory(path: &Path) -> Result<Option<()>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(Some(())),
        Ok(_) => Err(Error::Invalid("scene archive must be a non-symlink directory".into()).into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn scene_path(archive: &Path, revision: ContentId) -> PathBuf {
    archive.join(format!("{revision}.gbsc"))
}

fn read_scene_file(path: &Path) -> Result<Option<Vec<u8>>> {
    let wrapped = match crate::input::read_regular(
        path,
        MAX_FILE_BYTES + 32,
        "saved scene",
        "saved scene bytes",
    ) {
        Ok(bytes) => bytes,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let Some((hash, bytes)) = wrapped.split_at_checked(32) else {
        return Err(Error::Integrity("saved scene checksum is missing".into()).into());
    };
    if hash != ContentId::hash(bytes).as_bytes() {
        return Err(Error::Integrity("saved scene checksum differs".into()).into());
    }
    let mut bytes = wrapped;
    bytes.drain(..32);
    Ok(Some(bytes))
}

fn save_scene(archive: &Path, revision: ContentId, bytes: &[u8]) -> Result<()> {
    let path = scene_path(archive, revision);
    let mut temporary = tempfile::NamedTempFile::new_in(archive)?;
    temporary.write_all(ContentId::hash(bytes).as_bytes())?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(&path) {
        Ok(_) => {}
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            if read_scene_file(&path)?.as_deref() != Some(bytes) {
                return Err(Error::Invalid(
                    "this revision already has a different saved scene".into(),
                )
                .into());
            }
        }
        Err(error) => return Err(error.error.into()),
    }
    #[cfg(unix)]
    fs::File::open(archive)?.sync_all()?;
    Ok(())
}
