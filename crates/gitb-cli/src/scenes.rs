// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact-revision scene archives shared by the CLI and the local web viewer.

use clap::Subcommand;
use gitb_core::{
    ContentId, Error, Repository, Result,
    adapter::{
        Clock, NeverCancelled, OperationContext, OperationLimits,
        native::read_revision_declaration,
        scene::{SceneLimits, wire::verify_scene},
    },
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const MAX_FILE_COUNT: usize = 16;
pub(crate) const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;

#[derive(Subcommand)]
pub(crate) enum SceneCommand {
    /// Archive a verified host-generated scene for an exact retained revision.
    Attach {
        path: PathBuf,
        revision: ContentId,
        input: PathBuf,
    },
    /// Check whether an exact retained revision has a verified archived scene.
    Status { path: PathBuf, revision: ContentId },
    /// Export the original scene bytes to a new file.
    Export {
        path: PathBuf,
        revision: ContentId,
        output: PathBuf,
    },
}

pub(crate) fn run(command: SceneCommand) -> Result<SceneStatus> {
    match command {
        SceneCommand::Attach {
            path,
            revision,
            input,
        } => {
            let repo = Repository::open(&path)?;
            let bytes = read_export(&input, MAX_FILE_BYTES)?;
            attach(&repo, &path, revision, &bytes, ContentId::hash(&bytes))
        }
        SceneCommand::Status { path, revision } => {
            let repo = Repository::open(&path)?;
            status(&repo, &path, revision)
        }
        SceneCommand::Export {
            path,
            revision,
            output,
        } => {
            let repo = Repository::open(&path)?;
            repo.revision(revision)?;
            let bytes = read_archived(&repo, &path.join("scenes"), revision)?
                .ok_or_else(|| Error::Invalid("no saved scene for the selected revision".into()))?;
            let parent = output
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            if !fs::symlink_metadata(parent)?.is_dir() {
                return Err(Error::Invalid(
                    "scene output requires an existing real parent directory".into(),
                ));
            }
            publish_file(parent, &output, &bytes)?;
            Ok(summary(revision, Some(bytes.len())))
        }
    }
}

#[derive(Serialize)]
pub(crate) struct SceneStatus {
    revision: ContentId,
    available: bool,
    scene_bytes: Option<usize>,
}

fn summary(revision: ContentId, size: Option<usize>) -> SceneStatus {
    SceneStatus {
        revision,
        available: size.is_some(),
        scene_bytes: size,
    }
}

fn status(repo: &Repository, path: &Path, revision: ContentId) -> Result<SceneStatus> {
    repo.revision(revision)?;
    let bytes = read_archived(repo, &path.join("scenes"), revision)?;
    Ok(summary(revision, bytes.as_ref().map(Vec::len)))
}

fn attach(
    repo: &Repository,
    path: &Path,
    revision: ContentId,
    bytes: &[u8],
    digest: ContentId,
) -> Result<SceneStatus> {
    if verified_revision(repo, bytes)? != revision {
        return Err(Error::Invalid("local scene names another revision".into()));
    }
    let archive = ensure_archive(path)?;
    save_scene(&archive, revision, bytes, digest)?;
    Ok(summary(revision, Some(bytes.len())))
}

/// Host-controlled read-only producer directory, distinct from the archive and
/// repository. An editor request selects a digest, never a path.
pub(crate) struct SceneInbox {
    repository: PathBuf,
    directory: PathBuf,
}

impl SceneInbox {
    pub(crate) fn open(repository: &Path, directory: &Path) -> Result<Self> {
        check_inbox(directory)?;
        let repository = repository.canonicalize()?;
        let directory = directory.canonicalize()?;
        if directory.starts_with(&repository) || repository.starts_with(&directory) {
            return Err(Error::Invalid(
                "scene inbox and repository must be separate".into(),
            ));
        }
        Ok(Self {
            repository,
            directory,
        })
    }

    pub(crate) fn status(&self, repo: &Repository, revision: ContentId) -> Result<SceneStatus> {
        status(repo, &self.repository, revision)
    }

    pub(crate) fn attach(
        &self,
        repo: &Repository,
        revision: ContentId,
        digest: ContentId,
    ) -> Result<SceneStatus> {
        check_inbox(&self.directory)?;
        let bytes = read_export(&scene_path(&self.directory, digest), MAX_FILE_BYTES)?;
        if ContentId::hash(&bytes) != digest {
            return Err(Error::Invalid(
                "scene inbox file does not match its digest".into(),
            ));
        }
        attach(repo, &self.repository, revision, &bytes, digest)
    }
}

fn check_inbox(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err(Error::Invalid(
            "scene inbox must be a non-symlink directory".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(Error::Invalid(
                "scene inbox permissions must be private".into(),
            ));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(Error::Invalid(
                "scene inbox reparse points are unsupported".into(),
            ));
        }
    }
    Ok(())
}

fn read_export(path: &Path, maximum: usize) -> Result<Vec<u8>> {
    crate::input::read_regular(path, maximum, "local scene", "local scene file bytes")
}

#[derive(Default)]
pub(crate) struct LocalScenes {
    temporary: BTreeMap<ContentId, Arc<Vec<u8>>>,
    archive: Option<PathBuf>,
}

impl LocalScenes {
    pub(crate) fn load(repository: &Repository, paths: &[PathBuf]) -> Result<Self> {
        if paths.len() > MAX_FILE_COUNT {
            return Err(Error::Limit("local scene file count").into());
        }
        let mut scenes = BTreeMap::new();
        let mut remaining = MAX_TOTAL_BYTES;
        for path in paths {
            let bytes = read_export(path, remaining.min(MAX_FILE_BYTES))?;
            let revision = verified_revision(repository, &bytes)?;
            if scenes.contains_key(&revision) {
                return Err(Error::Invalid(
                    "multiple local scenes name the same revision".into(),
                ));
            }
            remaining -= bytes.len();
            scenes.insert(revision, Arc::new(bytes));
        }
        Ok(Self {
            temporary: scenes,
            archive: None,
        })
    }

    pub(crate) fn use_archive(mut self, root: &Path, save: bool) -> Result<Self> {
        let archive = if save {
            ensure_archive(root)?
        } else {
            let archive = root.join("scenes");
            if check_directory(&archive)?.is_none() {
                return Ok(self);
            }
            archive
        };
        if save {
            for (revision, bytes) in &self.temporary {
                save_scene(&archive, *revision, bytes, ContentId::hash(bytes))?;
            }
            self.temporary.clear();
        }
        self.archive = Some(archive);
        Ok(self)
    }

    pub(crate) fn get(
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
        Ok(read_archived(repository, archive, revision)?.map(Arc::new))
    }
}

fn ensure_archive(root: &Path) -> Result<PathBuf> {
    let archive = root.join("scenes");
    match fs::create_dir(&archive) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    check_directory(&archive)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "scene archive disappeared"))?;
    #[cfg(unix)]
    fs::File::open(root)?.sync_all()?;
    Ok(archive)
}

fn read_archived(
    repository: &Repository,
    archive: &Path,
    revision: ContentId,
) -> Result<Option<Vec<u8>>> {
    if check_directory(archive)?.is_none() {
        return Ok(None);
    }
    let Some(bytes) = read_scene_file(&scene_path(archive, revision))? else {
        return Ok(None);
    };
    if verified_revision(repository, &bytes)? != revision {
        return Err(Error::Invalid(
            "saved scene revision differs from its address".into(),
        ));
    }
    Ok(Some(bytes))
}

struct SceneClock(Instant);

impl Clock for SceneClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

fn verified_revision(repository: &Repository, bytes: &[u8]) -> Result<ContentId> {
    let limits = SceneLimits {
        max_scene_bytes: MAX_FILE_BYTES,
        ..SceneLimits::default()
    };
    let clock = SceneClock(Instant::now());
    let mut context = OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled)?;
    let (descriptor, _) = verify_scene(bytes, limits, &mut context)?;
    if descriptor.project != repository.project() {
        return Err(Error::Invalid("local scene names another project".into()));
    }
    let expected = read_revision_declaration(repository, descriptor.revision, &mut context)?
        .map(|(declaration_id, _)| declaration_id);
    if expected != Some(descriptor.adapter_declaration) {
        return Err(Error::Invalid(
            "local scene adapter declaration differs from revision".into(),
        ));
    }
    Ok(descriptor.revision)
}

fn check_directory(path: &Path) -> Result<Option<()>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(Some(())),
        Ok(_) => Err(Error::Invalid(
            "scene archive must be a non-symlink directory".into(),
        )),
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
        Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let Some((hash, bytes)) = wrapped.split_at_checked(32) else {
        return Err(Error::Invalid("saved scene checksum is missing".into()));
    };
    if hash != ContentId::hash(bytes).as_bytes() {
        return Err(Error::Invalid("saved scene checksum differs".into()));
    }
    let mut bytes = wrapped;
    bytes.drain(..32);
    Ok(Some(bytes))
}

fn save_scene(archive: &Path, revision: ContentId, bytes: &[u8], digest: ContentId) -> Result<()> {
    let path = scene_path(archive, revision);
    let mut temporary = tempfile::NamedTempFile::new_in(archive)?;
    temporary.write_all(digest.as_bytes())?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(&path) {
        Ok(_) => {}
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            if read_scene_file(&path)?.as_deref() != Some(bytes) {
                return Err(Error::Invalid(
                    "this revision already has a different saved scene".into(),
                ));
            }
        }
        Err(error) => return Err(error.error.into()),
    }
    #[cfg(unix)]
    fs::File::open(archive)?.sync_all()?;
    Ok(())
}

fn publish_file(parent: &Path, output: &Path, bytes: &[u8]) -> Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(output)
        .map_err(|error| error.error)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
