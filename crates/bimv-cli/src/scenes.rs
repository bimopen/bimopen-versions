// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact-revision scene archives shared by the CLI and the local web viewer.

use bimv_bimopen::{
    adapter::BimopenAdapter, native::archive2027::ArchiveAdapter, scene_input::HostSceneInput,
};
use bimv_core::{
    ContentId, Error, Repository, Result,
    adapter::{
        Clock, ModelAdapter, NeverCancelled, OperationContext, OperationLimits,
        native::read_revision_declaration,
        scene::{
            GeometryCoverage, IdentityCoverage, SCENE_PROTOCOL_VERSION, SceneCoverageDetails,
            SceneDescriptor, SceneLimits, wire::verify_scene,
        },
    },
};
use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

#[path = "scene_package.rs"]
mod package;
#[path = "scene_tiles.rs"]
mod tiles;
pub(crate) use tiles::{SceneTileReceipt, SpatialArchiveReport, copy_spatial};
pub(crate) const SPATIAL: &str = tiles::SPATIAL;
pub(crate) use package::{UnpackedScenes, transport};

const MAX_FILE_COUNT: usize = 16;
pub(crate) const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_PREVIEW_BYTES: usize = 2 * 1024 * 1024;
const MAX_PREVIEW_OBJECTS: usize = 10_000;
pub(crate) const EDITOR_SCENE_PACKAGE_BYTES: u64 = 128 * 1024 * 1024;
pub(crate) const EDITOR_SCENE_PACKAGE_SECONDS: u64 = 30;
pub(crate) const SCENE_PACKAGE_REVISION_LIMIT: usize = 256;
const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SceneLevel {
    #[default]
    Detail,
    Preview,
}

impl SceneLevel {
    fn max_bytes(self) -> usize {
        match self {
            Self::Detail => MAX_FILE_BYTES,
            Self::Preview => MAX_PREVIEW_BYTES,
        }
    }

    fn archive_entry(self, directory: &Path, revision: ContentId) -> PathBuf {
        match self {
            Self::Detail => directory.join(format!("{revision}.gbsc")),
            Self::Preview => directory.join(format!("{revision}.preview.gbsc")),
        }
    }
}

#[derive(Subcommand)]
pub(crate) enum SceneCommand {
    /// Archive a verified host-generated scene for an exact retained revision.
    Attach {
        path: PathBuf,
        revision: ContentId,
        input: PathBuf,
        #[arg(long, default_value_t = SceneLevel::Detail, value_enum)]
        level: SceneLevel,
    },
    /// Archive a manual BIMopen plugin capture for an independently selected revision.
    AttachBimopenCapture {
        path: PathBuf,
        revision: ContentId,
        input: PathBuf,
        /// Name of the captured view or extent.
        #[arg(long)]
        view_scope: String,
        /// Archive the geometry as spatial blocks instead of one scene.
        #[arg(long)]
        spatial: bool,
        /// Maximum mesh parts per block. All parts of one element stay together.
        #[arg(long, requires = "spatial", value_parser = clap::value_parser!(u16).range(1..=10_000))]
        max_meshes_per_block: Option<u16>,
    },
    /// Archive a set of independently readable spatial blocks for a retained revision.
    AttachTiles {
        path: PathBuf,
        revision: ContentId,
        #[arg(long, required = true)]
        tile: Vec<PathBuf>,
    },
    /// Check whether an exact retained revision has a verified archived scene.
    Status {
        path: PathBuf,
        revision: ContentId,
        #[arg(long, default_value_t = SceneLevel::Detail, value_enum)]
        level: SceneLevel,
    },
    /// Export the original scene bytes to a new file.
    Export {
        path: PathBuf,
        revision: ContentId,
        output: PathBuf,
        #[arg(long, default_value_t = SceneLevel::Detail, value_enum)]
        level: SceneLevel,
    },
    /// Package both available scene levels for explicitly selected revisions.
    Pack {
        path: PathBuf,
        output: PathBuf,
        #[arg(long, required = true)]
        revision: Vec<ContentId>,
        /// Keep the version-1 package format used by resumable scene transfer.
        #[arg(long)]
        without_spatial: bool,
        #[command(flatten)]
        limits: ScenePackageLimits,
    },
    /// Add scenes for revisions already retained by the local repository.
    Unpack {
        path: PathBuf,
        input: PathBuf,
        /// Independently expected index digest printed by pack.
        #[arg(long)]
        expected_index: Option<ContentId>,
        #[command(flatten)]
        limits: ScenePackageLimits,
    },
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct SceneAttachmentLimits {
    max_bytes: usize,
    max_seconds: u64,
}

impl SceneAttachmentLimits {
    pub(crate) fn new(max_bytes: Option<usize>, max_seconds: Option<u64>) -> Result<Self> {
        let max_bytes = max_bytes.unwrap_or(EDITOR_SCENE_PACKAGE_BYTES as usize);
        let max_seconds = max_seconds.unwrap_or(EDITOR_SCENE_PACKAGE_SECONDS);
        if !(1..=tiles::MAX_SET_BYTES).contains(&max_bytes) {
            return Err(Error::Limit("editor spatial attachment bytes"));
        }
        if !(1..=120).contains(&max_seconds) {
            return Err(Error::Limit("editor spatial attachment duration"));
        }
        Ok(Self {
            max_bytes,
            max_seconds,
        })
    }
}

#[derive(Args)]
pub(crate) struct ScenePackageLimits {
    /// Maximum total package bytes, including scene checksums and index.
    #[arg(long, default_value_t = 4 * 1024 * 1024 * 1024)]
    max_bytes: u64,
    /// Cooperative duration for validating and preparing the package.
    #[arg(long, default_value_t = 600)]
    max_seconds: u64,
}

pub(crate) fn run(command: SceneCommand) -> Result<Value> {
    let report = match command {
        SceneCommand::Attach {
            path,
            revision,
            input,
            level,
        } => {
            let repo = Repository::open(&path)?;
            let bytes = read_export(&input, level.max_bytes())?;
            attach(
                &repo,
                &path,
                revision,
                level,
                &bytes,
                ContentId::hash(&bytes),
            )
        }
        SceneCommand::AttachBimopenCapture {
            path,
            revision,
            input,
            view_scope,
            spatial,
            max_meshes_per_block,
        } => {
            let spatial_mesh_limit =
                spatial.then(|| usize::from(max_meshes_per_block.unwrap_or(10_000)));
            return attach_bimopen_capture(&path, revision, &input, view_scope, spatial_mesh_limit);
        }
        SceneCommand::AttachTiles {
            path,
            revision,
            tile,
        } => {
            let repo = Repository::open(&path)?;
            return scene_json(tiles::attach(&repo, &path, revision, &tile)?);
        }
        SceneCommand::Status {
            path,
            revision,
            level,
        } => {
            let repo = Repository::open(&path)?;
            status(&repo, &path, revision, level)
        }
        SceneCommand::Export {
            path,
            revision,
            output,
            level,
        } => {
            let repo = Repository::open(&path)?;
            repo.revision(revision)?;
            let bytes = read_archived(&repo, &path.join("scenes"), revision, level)?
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
        SceneCommand::Pack {
            path,
            output,
            revision,
            without_spatial,
            limits,
        } => {
            return scene_json(package::pack(
                &path,
                &output,
                revision,
                limits,
                !without_spatial,
            )?);
        }
        SceneCommand::Unpack {
            path,
            input,
            expected_index,
            limits,
        } => {
            return scene_json(package::unpack(&path, &input, expected_index, limits)?);
        }
    }?;
    scene_json(report)
}

fn scene_json(report: impl Serialize) -> Result<Value> {
    serde_json::to_value(report)
        .map_err(|error| Error::Invalid(format!("could not encode scene report: {error}")))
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

fn status(
    repo: &Repository,
    path: &Path,
    revision: ContentId,
    level: SceneLevel,
) -> Result<SceneStatus> {
    repo.revision(revision)?;
    let bytes = read_archived(repo, &path.join("scenes"), revision, level)?;
    Ok(summary(revision, bytes.as_ref().map(Vec::len)))
}

fn attach(
    repo: &Repository,
    path: &Path,
    revision: ContentId,
    level: SceneLevel,
    bytes: &[u8],
    digest: ContentId,
) -> Result<SceneStatus> {
    if verified_revision(repo, bytes, level)? != revision {
        return Err(Error::Invalid("local scene names another revision".into()));
    }
    let archive = ensure_archive(path)?;
    save_scene(&archive, revision, level, bytes, digest)?;
    Ok(summary(revision, Some(bytes.len())))
}

struct CaptureInput<R> {
    reader: R,
    digest: Sha256,
    bytes: usize,
}

impl<R: Read> Read for CaptureInput<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let count = self.reader.read(output)?;
        self.digest.update(&output[..count]);
        self.bytes += count;
        Ok(count)
    }
}

fn attach_bimopen_capture(
    path: &Path,
    revision: ContentId,
    input: &Path,
    view_scope: String,
    spatial_mesh_limit: Option<usize>,
) -> Result<Value> {
    if view_scope.trim().is_empty()
        || view_scope.len() > 200
        || view_scope.chars().any(char::is_control)
    {
        return Err(Error::Invalid(
            "capture view scope must contain 1 to 200 printable bytes".into(),
        ));
    }
    let repo = Repository::open(path)?;
    let clock = SceneClock(Instant::now());
    let mut context = OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled)?;
    let (adapter_declaration, declaration) =
        read_revision_declaration(&repo, revision, &mut context)?
            .ok_or_else(|| Error::Invalid("capture revision has no adapter declaration".into()))?;
    let adapter = &declaration.descriptor.adapter_id;
    if adapter != &ArchiveAdapter::default().descriptor().adapter_id
        && adapter != &BimopenAdapter::default().descriptor().adapter_id
    {
        return Err(Error::Invalid(
            "capture revision does not use a BIMopen adapter".into(),
        ));
    }
    let (reader, expected_bytes) = crate::input::open_regular(
        input,
        MAX_FILE_BYTES,
        "BIMopen scene capture",
        "BIMopen scene capture bytes",
    )?;
    let limits = SceneLimits {
        max_scene_bytes: MAX_FILE_BYTES,
        ..SceneLimits::default()
    };
    let mut capture = CaptureInput {
        reader,
        digest: Sha256::new(),
        bytes: 0,
    };
    let scene = HostSceneInput::from_plugin_capture(&mut capture, limits, &mut context)
        .map_err(|error| Error::Invalid(error.to_string()))?;
    if capture.bytes != expected_bytes {
        return Err(Error::Invalid(
            "BIMopen scene capture length changed while reading".into(),
        ));
    }
    let bounds = scene
        .bounds()
        .ok_or_else(|| Error::Invalid("BIMopen capture contains no mesh geometry".into()))?;
    let scene_id = ContentId::from_bytes(capture.digest.finalize().into());
    let descriptor = SceneDescriptor {
        protocol_version: SCENE_PROTOCOL_VERSION,
        project: repo.project(),
        revision,
        adapter_declaration,
        scene_id,
        generator_id: "bimopen.command-capture".into(),
        generator_version: "1".into(),
        coordinate_system: "bimopen-model".into(),
        units: "m".into(),
        geometry_scope: view_scope,
        bounds,
        object_count: 0,
        identity_coverage: IdentityCoverage::RepresentationOnly,
        geometry_coverage: GeometryCoverage::Partial,
    };
    let coverage = SceneCoverageDetails { omissions: vec![
        "The command capture reports the geometry returned for this view without certifying full view coverage.".into(),
    ] };
    if let Some(max_objects) = spatial_mesh_limit {
        let attachment = SceneAttachmentLimits::new(None, None)?;
        let stage = private_archive_stage(path, ".capture-tiles-")?;
        let digests = scene.stage_wire_tiles(
            descriptor,
            coverage,
            stage.path(),
            SceneLimits {
                max_objects,
                ..limits
            },
            attachment.max_bytes,
            &mut context,
        )?;
        return scene_json(tiles::attach_digests(
            &repo,
            path,
            stage.path(),
            revision,
            &digests,
            attachment,
        )?);
    }
    let mut bytes = Vec::new();
    scene.write_wire_scene(descriptor, coverage, &mut bytes, limits, &mut context)?;
    scene_json(attach(
        &repo,
        path,
        revision,
        SceneLevel::Detail,
        &bytes,
        ContentId::hash(&bytes),
    )?)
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

    pub(crate) fn attach_tiles(
        &self,
        repo: &Repository,
        revision: ContentId,
        digests: &[ContentId],
        limits: SceneAttachmentLimits,
    ) -> Result<SceneTileReceipt> {
        check_inbox(&self.directory)?;
        tiles::attach_digests(
            repo,
            &self.repository,
            &self.directory,
            revision,
            digests,
            limits,
        )
    }

    pub(crate) fn import_package(
        &self,
        repo: &Repository,
        expected_index: ContentId,
        include_spatial: bool,
    ) -> Result<UnpackedScenes> {
        check_inbox(&self.directory)?;
        let input = self.directory.join(expected_index.to_string());
        let prepared = package::prepare_selection(
            repo,
            &self.repository,
            &input,
            Some(expected_index),
            ScenePackageLimits {
                max_bytes: EDITOR_SCENE_PACKAGE_BYTES,
                max_seconds: EDITOR_SCENE_PACKAGE_SECONDS,
            },
            include_spatial,
        )?;
        // Scene-only installation can be retried on this connection. Native
        // repository errors from verification above keep their own codes.
        prepared
            .publish()
            .map_err(|error| Error::Io(io::Error::other(error)))
    }

    pub(crate) fn status(
        &self,
        repo: &Repository,
        revision: ContentId,
        level: SceneLevel,
    ) -> Result<SceneStatus> {
        status(repo, &self.repository, revision, level)
    }

    pub(crate) fn attach(
        &self,
        repo: &Repository,
        revision: ContentId,
        digest: ContentId,
        level: SceneLevel,
    ) -> Result<SceneStatus> {
        check_inbox(&self.directory)?;
        let bytes = read_export(
            &self.directory.join(format!("{digest}.gbsc")),
            level.max_bytes(),
        )?;
        if ContentId::hash(&bytes) != digest {
            return Err(Error::Invalid(
                "scene inbox file does not match its digest".into(),
            ));
        }
        attach(repo, &self.repository, revision, level, &bytes, digest)
    }
}

pub(crate) struct SceneOutbox {
    repository: PathBuf,
    directory: PathBuf,
    limits: bimv_exchange::transfer::Limits,
}

impl SceneOutbox {
    pub(crate) fn open(
        repository: &Path,
        directory: &Path,
        limits: bimv_exchange::transfer::Limits,
    ) -> Result<Self> {
        let paths = SceneInbox::open(repository, directory)?;
        Ok(Self {
            repository: paths.repository,
            directory: paths.directory,
            limits,
        })
    }

    pub(crate) fn publish(
        &self,
        repo: &Repository,
        revision: ContentId,
        include_spatial: bool,
    ) -> Result<transport::PreparedTransfer> {
        check_inbox(&self.directory)?;
        transport::publish_revision(
            repo,
            &self.repository,
            &self.directory,
            revision,
            self.limits,
            include_spatial,
        )
        .map_err(|error| match error {
            Error::StorageUncertain(_) => Error::Io(io::Error::other(error)),
            error => error,
        })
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
            return Err(Error::Limit("local scene file count"));
        }
        let mut scenes = BTreeMap::new();
        let mut remaining = MAX_TOTAL_BYTES;
        for path in paths {
            let bytes = read_export(path, remaining.min(MAX_FILE_BYTES))?;
            let revision = verified_revision(repository, &bytes, SceneLevel::Detail)?;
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
            check_directory(&archive)?;
            archive
        };
        if save {
            for (revision, bytes) in &self.temporary {
                save_scene(
                    &archive,
                    *revision,
                    SceneLevel::Detail,
                    bytes,
                    ContentId::hash(bytes),
                )?;
            }
            self.temporary.clear();
        }
        self.archive = Some(archive);
        Ok(self)
    }

    pub(crate) fn spatial(
        &self,
        repo: &Repository,
        revision: ContentId,
        tile: Option<ContentId>,
    ) -> Result<Option<Vec<u8>>> {
        let Some(root) = self.archive.as_deref().and_then(Path::parent) else {
            return Ok(None);
        };
        tiles::read(repo, root, revision, tile)
    }

    pub(crate) fn get(
        &self,
        repository: &Repository,
        revision: ContentId,
        level: SceneLevel,
    ) -> Result<Option<Arc<Vec<u8>>>> {
        if level == SceneLevel::Detail
            && let Some(bytes) = self.temporary.get(&revision).cloned()
        {
            return Ok(Some(bytes));
        }
        let Some(archive) = &self.archive else {
            return Ok(None);
        };
        Ok(read_archived(repository, archive, revision, level)?.map(Arc::new))
    }
}

const MAX_BACKUP_SCENES: usize = 4096;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SceneArchiveReport {
    pub(crate) count: usize,
    pub(crate) bytes: u64,
    pub(crate) digest: ContentId,
}

type SceneEntries = BTreeMap<(ContentId, SceneLevel), PathBuf>;

struct SceneInventory {
    fingerprint: Vec<u8>,
    count: usize,
    bytes: u64,
}

impl SceneInventory {
    fn new() -> Self {
        Self {
            fingerprint: b"bimv-scene-set-v1".to_vec(),
            count: 0,
            bytes: 0,
        }
    }

    fn add(&mut self, revision: ContentId, level: SceneLevel, bytes: u64, digest: ContentId) {
        self.fingerprint.extend_from_slice(revision.as_bytes());
        self.fingerprint.push(match level {
            SceneLevel::Detail => 0,
            SceneLevel::Preview => 1,
        });
        self.fingerprint.extend_from_slice(&bytes.to_be_bytes());
        self.fingerprint.extend_from_slice(digest.as_bytes());
        self.bytes += bytes + 32;
        self.count += 1;
    }

    fn report(self) -> SceneArchiveReport {
        SceneArchiveReport {
            count: self.count,
            bytes: self.bytes,
            digest: ContentId::hash(&self.fingerprint),
        }
    }
}

pub(crate) fn copy_archive(
    repository: &Repository,
    source: &Path,
    destination: &Path,
    max_bytes: u64,
    deadline: Instant,
    required: bool,
    allow_spatial: bool,
) -> Result<SceneArchiveReport> {
    let entries = archive_entries(source, deadline, required, allow_spatial)?;
    copy_entries(repository, &entries, destination, max_bytes, deadline)
}

fn check_scene_time(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(Error::Limit("scene archive duration"));
    }
    Ok(())
}

fn archive_entries(
    source: &Path,
    deadline: Instant,
    required: bool,
    allow_spatial: bool,
) -> Result<SceneEntries> {
    check_scene_time(deadline)?;
    let mut entries = BTreeMap::new();
    if check_directory(source)?.is_some() {
        for entry in fs::read_dir(source)? {
            check_scene_time(deadline)?;
            let entry = entry?;
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| Error::Invalid("invalid scene archive file name".into()))?;
            if allow_spatial && name == SPATIAL && check_directory(&entry.path())?.is_some() {
                continue;
            }
            if entries.len() == MAX_BACKUP_SCENES {
                return Err(Error::Limit("scene archive count"));
            }
            let (id, level) = if let Some(id) = name.strip_suffix(".preview.gbsc") {
                (id, SceneLevel::Preview)
            } else if let Some(id) = name.strip_suffix(".gbsc") {
                (id, SceneLevel::Detail)
            } else {
                return Err(Error::Invalid("invalid scene archive file name".into()));
            };
            let revision: ContentId = id.parse()?;
            if id != revision.to_string()
                || entries.insert((revision, level), entry.path()).is_some()
            {
                return Err(Error::Invalid(
                    "noncanonical or duplicate scene archive file name".into(),
                ));
            }
        }
    } else if required {
        return Err(Error::Invalid("scene archive directory is missing".into()));
    }

    Ok(entries)
}

pub(crate) fn create_archive_directory(destination: &Path) -> Result<()> {
    let mut directory = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.recursive(false).create(destination)?;
    Ok(())
}

pub(crate) fn private_archive_stage(parent: &Path, prefix: &str) -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    Ok(builder.prefix(prefix).tempdir_in(parent)?)
}

pub(crate) fn sync_archive_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn copy_entries(
    repository: &Repository,
    entries: &SceneEntries,
    destination: &Path,
    max_bytes: u64,
    deadline: Instant,
) -> Result<SceneArchiveReport> {
    create_archive_directory(destination)?;
    let mut inventory = SceneInventory::new();
    for (&(revision, level), path) in entries {
        check_scene_time(deadline)?;
        let remaining = max_bytes - inventory.bytes;
        let payload_limit = remaining
            .checked_sub(32)
            .ok_or(Error::Limit("scene archive bytes"))?
            .min(level.max_bytes() as u64) as usize;
        let bytes = read_scene_file(path, payload_limit)?
            .ok_or_else(|| Error::Invalid("scene archive file disappeared".into()))?;
        let time_left = deadline.saturating_duration_since(Instant::now());
        if time_left.is_zero() {
            return Err(Error::Limit("scene archive duration"));
        }
        if verified_revision_with_time(repository, &bytes, level, time_left)? != revision {
            return Err(Error::Invalid(
                "scene archive file names another revision".into(),
            ));
        }
        let digest = ContentId::hash(&bytes);
        write_scene_entry(destination, revision, level, &bytes, digest)?;
        inventory.add(revision, level, bytes.len() as u64, digest);
    }
    sync_archive_directory(destination)?;
    check_scene_time(deadline)?;
    Ok(inventory.report())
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
    level: SceneLevel,
) -> Result<Option<Vec<u8>>> {
    if check_directory(archive)?.is_none() {
        return Ok(None);
    }
    let Some(bytes) = read_scene_file(&level.archive_entry(archive, revision), level.max_bytes())?
    else {
        return Ok(None);
    };
    if verified_revision(repository, &bytes, level)? != revision {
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

fn verified_revision(
    repository: &Repository,
    bytes: &[u8],
    level: SceneLevel,
) -> Result<ContentId> {
    verified_revision_with_time(
        repository,
        bytes,
        level,
        OperationLimits::default().max_duration,
    )
}

fn verified_revision_with_time(
    repository: &Repository,
    bytes: &[u8],
    level: SceneLevel,
    time_left: Duration,
) -> Result<ContentId> {
    Ok(verified_descriptor(repository, bytes, level, time_left)?.revision)
}

fn verified_descriptor(
    repository: &Repository,
    bytes: &[u8],
    level: SceneLevel,
    time_left: Duration,
) -> Result<SceneDescriptor> {
    let mut limits = SceneLimits {
        max_scene_bytes: level.max_bytes(),
        ..SceneLimits::default()
    };
    if level == SceneLevel::Preview {
        limits.max_objects = MAX_PREVIEW_OBJECTS;
    }
    let clock = SceneClock(Instant::now());
    let mut operations = OperationLimits::default();
    operations.max_duration = operations.max_duration.min(time_left);
    let mut context = OperationContext::new(operations, &clock, &NeverCancelled)?;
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
    Ok(descriptor)
}

pub(crate) fn check_directory(path: &Path) -> Result<Option<()>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if metadata.file_attributes() & 0x400 != 0 {
                    return Err(Error::Invalid(
                        "scene directory reparse points are unsupported".into(),
                    ));
                }
            }
            Ok(Some(()))
        }
        Ok(_) => Err(Error::Invalid(
            "scene archive must be a non-symlink directory".into(),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn read_scene_file(path: &Path, max_bytes: usize) -> Result<Option<Vec<u8>>> {
    let wrapped = match crate::input::read_regular(
        path,
        max_bytes + 32,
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

fn save_scene(
    archive: &Path,
    revision: ContentId,
    level: SceneLevel,
    bytes: &[u8],
    digest: ContentId,
) -> Result<()> {
    write_scene_entry(archive, revision, level, bytes, digest)?;
    sync_archive_directory(archive)
}

fn write_scene_entry(
    archive: &Path,
    revision: ContentId,
    level: SceneLevel,
    bytes: &[u8],
    digest: ContentId,
) -> Result<()> {
    let path = level.archive_entry(archive, revision);
    let mut temporary = tempfile::NamedTempFile::new_in(archive)?;
    temporary.write_all(digest.as_bytes())?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(&path) {
        Ok(_) => {}
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            if read_scene_file(&path, level.max_bytes())?.as_deref() != Some(bytes) {
                return Err(Error::Invalid(
                    "this revision already has a different saved scene".into(),
                ));
            }
        }
        Err(error) => return Err(error.error.into()),
    }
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
