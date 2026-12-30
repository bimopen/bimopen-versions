// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Loopback-only browser view of one selected repository with bounded local review writes.

use crate::scenes::{LocalScenes, SceneLevel};
use bimv_core::{
    ContentId, Error, ProjectId, Repository, RepositoryProfile, RevisionEnvelope, TransactionId,
    adapter::{
        Clock, ModelAdapter, NeverCancelled, OperationContext, OperationLimits,
        native::read_revision_declaration,
        opaque::OpaqueAdapter,
        scene::{
            SceneLimits, SceneProvider,
            wire::{SCENE_WIRE_GROUPED_VERSION, SCENE_WIRE_PRESENTATION_VERSION, write_scene},
        },
    },
    ref_event::MAX_RETAINED_REF_EVENT_ROWS,
    review::{Anchor, Proposal, ReplacementRequest},
    revision_graph::GraphLimits,
};
use clap::Args;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const MAX_REQUEST_LINE: usize = 4096;
const MAX_HEADER_LINE: usize = 4096;
const MAX_HEADER_BYTES: usize = 16 << 10;
const MAX_HEADERS: usize = 32;
const MAX_TARGET: usize = 2048;
const MAX_BODY_BYTES: usize = 12 << 10;
const MAX_BRANCH_PAGE: u16 = 64;
const MAX_HISTORY: u16 = 64;
const MAX_REVIEW_PAGE: u16 = 50;
const MAX_REVISION_COUNT: usize = 100_000;
const REQUEST_DEADLINE: Duration = Duration::from_secs(5);
const READ_IDLE_TIMEOUT: Duration = Duration::from_millis(250);
const SCENE_WRITE_TIMEOUT: Duration = Duration::from_secs(300);
const SCENE_HTTP_BUFFER_BYTES: usize = 64 * 1024;
const BAD_REQUEST: u16 = 400;
mod csv;
mod markdown;
mod text_diff;
mod workspace;

#[derive(Args)]
pub(crate) struct WebArgs {
    /// One explicitly selected local repository. The web service cannot choose other paths.
    #[arg(required_unless_present = "workspace", requires = "project")]
    path: Option<PathBuf>,
    /// Independently expected project identity.
    #[arg(long, requires = "path")]
    project: Option<ProjectId>,
    /// Open a local user page and explicitly configured repositories from a JSON file.
    #[arg(long, conflicts_with_all = ["path", "project", "title", "model_name", "scene_files", "save_scenes"])]
    workspace: Option<PathBuf>,
    #[command(flatten)]
    presentation: ProjectPresentation,
    /// Attach a host-exported GBSC scene. Repeat for different retained revisions.
    #[arg(long = "scene-file")]
    scene_files: Vec<PathBuf>,
    /// Keep the supplied scenes in the local repository, keyed by revision.
    #[arg(long, requires = "scene_files")]
    save_scenes: bool,
}

#[derive(Args, Default)]
struct ProjectPresentation {
    /// Display name for the project home.
    #[arg(long, value_parser = display_name)]
    title: Option<String>,
    /// Display name of the model on each branch. This does not open a file.
    #[arg(long, value_parser = display_name)]
    model_name: Option<String>,
}

fn display_name(name: &str) -> Result<String, String> {
    if name.trim().is_empty() || name.len() > 200 || name.chars().any(char::is_control) {
        return Err("display name must contain 1 to 200 bytes of printable text".into());
    }
    Ok(name.trim().to_owned())
}

#[derive(Clone)]
struct WebSession {
    host: String,
    token: [u8; 32],
}

#[derive(Clone)]
struct Request {
    method: String,
    target: String,
    host: Option<String>,
    origin: Option<String>,
    authorization: Option<String>,
    content_type: Option<String>,
    content_length: Option<usize>,
    transfer_encoding: bool,
    body: Vec<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalCommentRequest {
    review: TransactionId,
    expected_head: ContentId,
    transaction: TransactionId,
    anchor: Option<Anchor>,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenReviewRequest {
    transaction: TransactionId,
    source_branch: String,
    source: ContentId,
    destination_branch: String,
    destination: ContentId,
    base: Option<ContentId>,
    title: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CloseReviewRequest {
    review: TransactionId,
    expected_head: ContentId,
    transaction: TransactionId,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplaceReviewRequest {
    review: TransactionId,
    expected_head: ContentId,
    replacement: TransactionId,
    reason: String,
    proposal: OpenReviewRequest,
}

fn review_write_response(result: bimv_core::Result<Vec<u8>>) -> Response {
    match result {
        Ok(bytes) => Response::json(200, bytes),
        Err(error) => {
            let status = match error {
                Error::Io(_)
                | Error::Storage(_)
                | Error::StorageBusy(_)
                | Error::StorageUncertain(_)
                | Error::StorageQuarantined(_) => 503,
                Error::HeadChanged => 409,
                _ => 400,
            };
            Response::text(status, &error.to_string())
        }
    }
}

#[derive(Serialize)]
struct HistoryRow {
    revision: ContentId,
    parents: Vec<ContentId>,
    root: Option<ContentId>,
    transaction: bimv_core::TransactionId,
    message: String,
}

impl HistoryRow {
    fn new(revision: ContentId, envelope: &RevisionEnvelope) -> Self {
        Self {
            revision,
            parents: envelope.parents().to_vec(),
            root: envelope.root(),
            transaction: envelope.transaction(),
            message: envelope.message().into(),
        }
    }
}

struct HistoryIndex {
    branch: String,
    tip: ContentId,
    graph: Arc<bimv_core::revision_graph::GraphResult<Vec<ContentId>>>,
}

type Accepted = io::Result<(TcpStream, SocketAddr)>;

struct WebStop {
    requested: AtomicBool,
    active: Mutex<Option<TcpStream>>,
    wake: mpsc::SyncSender<Option<Accepted>>,
}

impl WebStop {
    fn requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    fn active(&self) -> MutexGuard<'_, Option<TcpStream>> {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn request(&self) {
        self.requested.store(true, Ordering::Release);
        if let Some(stream) = self.active().as_ref() {
            // Wake blocked socket I/O while any repository work finishes.
            let _ = stream.shutdown(Shutdown::Both);
        }
        // A full queue already wakes the serving thread.
        let _ = self.wake.try_send(None);
    }
}

struct WebServer {
    session: WebSession,
    stop: Arc<WebStop>,
    incoming: mpsc::Receiver<Option<Accepted>>,
}

impl WebServer {
    fn bind() -> Result<Self, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
        let host = listener.local_addr()?.to_string();
        let mut token = [0_u8; 32];
        getrandom::fill(&mut token)?;
        let (accepted, incoming) = mpsc::sync_channel(1);
        let stop = Arc::new(WebStop {
            requested: AtomicBool::new(false),
            active: Mutex::new(None),
            wake: accepted.clone(),
        });
        // The accept thread holds only the listener. It may remain parked in
        // accept until the process exits without delaying repository release.
        thread::Builder::new()
            .name("bimv-web-accept".into())
            .spawn(move || {
                loop {
                    let connection = listener.accept();
                    let failed = match &connection {
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        result => result.is_err(),
                    };
                    if accepted.send(Some(connection)).is_err() || failed {
                        break;
                    }
                }
            })?;
        Ok(Self {
            session: WebSession { host, token },
            stop,
            incoming,
        })
    }

    fn url(&self) -> String {
        format!(
            "http://{}/#{}",
            self.session.host,
            hex::encode(self.session.token)
        )
    }

    fn serve(self, mut workspace: workspace::Workspace) -> io::Result<()> {
        while !self.stop.requested() {
            let Some(connection) = self.incoming.recv().map_err(io::Error::other)? else {
                break;
            };
            if self.stop.requested() {
                break;
            }
            let (stream, peer) = connection?;
            if !accept_peer(peer) {
                continue;
            }
            {
                let mut active = self.stop.active();
                if self.stop.requested() {
                    break;
                }
                *active = Some(stream.try_clone()?);
            }
            let _ = handle_connection(&mut workspace, stream, &self.stop);
            drop(self.stop.active().take());
        }
        Ok(())
    }
}

pub(crate) fn run(args: WebArgs) -> Result<(), Box<dyn std::error::Error>> {
    let server = WebServer::bind()?;
    let stop = Arc::clone(&server.stop);
    ctrlc::set_handler(move || stop.request())?;
    let workspace = workspace::Workspace::open(args, server.session.clone())?;
    if !server.stop.requested() {
        eprintln!(
            "BIMopen Versions local web view: {}\nPress Ctrl-C to stop.",
            server.url()
        );
    }
    server.serve(workspace)?;
    Ok(())
}

pub(crate) struct EditorPreview {
    url: String,
    stop: Arc<WebStop>,
    server: Option<thread::JoinHandle<io::Result<()>>>,
}

impl EditorPreview {
    pub(crate) fn start(
        path: &Path,
        repo: Arc<Repository>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let server = WebServer::bind()?;
        let workspace = workspace::Workspace::single(WebService {
            repo,
            session: server.session.clone(),
            presentation: ProjectPresentation::default(),
            scene_files: LocalScenes::default().use_archive(path, false)?,
            scene_provider: None,
            history_index: None,
            merge_base_cache: crate::merge_base_cache::MergeBaseCache::new(GraphLimits {
                max_duration: Duration::from_secs(3),
                ..GraphLimits::default()
            }),
            allow_review_writes: false,
        })?;
        let url = server.url();
        let stop = Arc::clone(&server.stop);
        let server = thread::Builder::new()
            .name("bimv-editor-preview".into())
            .spawn(move || server.serve(workspace))?;
        Ok(Self {
            url,
            stop,
            server: Some(server),
        })
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for EditorPreview {
    fn drop(&mut self) {
        self.stop.request();
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

struct WebService {
    repo: Arc<Repository>,
    session: WebSession,
    presentation: ProjectPresentation,
    scene_files: LocalScenes,
    scene_provider: Option<Arc<dyn SceneProvider + Send + Sync>>,
    allow_review_writes: bool,
    /// Keep one bounded graph order so paging does not repeat the full DAG walk.
    history_index: Option<HistoryIndex>,
    merge_base_cache: crate::merge_base_cache::MergeBaseCache,
}

fn handle_connection(
    service: &mut workspace::Workspace,
    mut stream: TcpStream,
    stop: &WebStop,
) -> io::Result<()> {
    stream.set_read_timeout(Some(READ_IDLE_TIMEOUT))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.set_nodelay(true)?;
    let request = read_request(&mut stream);
    if stop.requested() {
        return Ok(());
    }
    let response = match request {
        Ok(request) => service.respond(request),
        Err(status) => Response::text(status, "Bad request"),
    };
    if response.scene.is_some() {
        stream.set_write_timeout(Some(SCENE_WRITE_TIMEOUT))?;
    }
    write_response(&mut stream, response)
}

impl WebService {
    fn open(
        path: &std::path::Path,
        project: ProjectId,
        presentation: ProjectPresentation,
        session: WebSession,
        scene_files: &[PathBuf],
        save_scenes: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let repo = Repository::open(path)?;
        if repo.project() != project {
            return Err("repository project does not match expected project identity".into());
        }
        repo.check_storage_health()?;
        let scene_files = LocalScenes::load(&repo, scene_files)?.use_archive(path, save_scenes)?;
        Ok(Self {
            repo: Arc::new(repo),
            session,
            presentation,
            scene_files,
            history_index: None,
            merge_base_cache: crate::merge_base_cache::MergeBaseCache::new(GraphLimits {
                max_duration: Duration::from_secs(3),
                ..GraphLimits::default()
            }),
            scene_provider: None,
            allow_review_writes: true,
        })
    }

    fn respond(&mut self, request: &Request) -> Response {
        if request.method != "GET" && (!self.allow_review_writes || request.method != "POST") {
            let allowed = if self.allow_review_writes {
                "GET, POST"
            } else {
                "GET"
            };
            return Response::text(405, "Method not allowed").header("Allow", allowed);
        }
        if let Err((status, message)) = validate_request(&self.session, request) {
            return Response::text(status, message);
        }
        if request.method == "POST" {
            match self.review_writes_available() {
                Ok(true) => {}
                Ok(false) => {
                    return Response::text(
                        405,
                        "This repository profile does not support local review writes.",
                    )
                    .header("Allow", "GET");
                }
                Err(error) => return review_write_response(Err(error)),
            }
            return match request.target.as_str() {
                "/api/review-comment" => match self.add_local_comment(&request.body) {
                    Ok(bytes) => Response::json(200, bytes),
                    Err(message) => Response::text(400, &message),
                },
                "/api/review-open" => review_write_response(self.open_local_review(&request.body)),
                "/api/review-close" => {
                    review_write_response(self.close_local_review(&request.body))
                }
                "/api/review-replace" => {
                    review_write_response(self.replace_local_review(&request.body))
                }
                _ => Response::text(404, "Not found"),
            };
        }
        if request.target == "/" {
            return Response::asset(
                200,
                "text/html; charset=utf-8",
                include_str!("webui/index.html"),
            );
        }
        if let Some(asset) = shared_asset(&request.target) {
            return asset;
        }
        if request.target.starts_with("/api/file-download?") {
            let revision = match revision_query(&request.target) {
                Ok(revision) => revision,
                Err(message) => return Response::text(400, &message),
            };
            return match crate::opaque::prepare_download(&self.repo, revision) {
                Ok((file, length)) => {
                    let mut response = Response::asset(200, "application/octet-stream", "")
                        .header("Content-Disposition", "attachment");
                    response.attachment = Some((file, length));
                    response
                }
                Err(Error::Limit(_)) => {
                    Response::text(413, "File exceeds the browser download limits.")
                }
                Err(Error::Missing(_)) => Response::text(404, "Saved file revision was not found."),
                Err(Error::Invalid(message)) => Response::text(400, &message),
                Err(_) => Response::text(500, "Saved file could not be verified."),
            };
        }
        if request.target.starts_with("/api/file-png?") {
            let revision = match revision_query(&request.target) {
                Ok(revision) => revision,
                Err(message) => return Response::text(400, &message),
            };
            return match crate::opaque::preview_png(&self.repo, revision) {
                Ok(bytes) => Response::asset(200, "image/png", "").with_body(bytes),
                Err(Error::Limit(_)) => Response::text(413, "File exceeds the PNG preview limits."),
                Err(Error::Missing(_)) => Response::text(404, "Saved file revision was not found."),
                Err(Error::Invalid(message)) => Response::text(400, &message),
                Err(_) => Response::text(500, "Saved image could not be verified."),
            };
        }
        if request.target.starts_with("/api/file-diff?") {
            let (before, after) = match comparison_query(&request.target) {
                Ok(pair) => pair,
                Err(message) => return Response::text(400, &message),
            };
            let result = crate::opaque::preview_text(&self.repo, before).and_then(|base| {
                let target = crate::opaque::preview_text(&self.repo, after)?;
                text_diff::document(&base, &target)
            });
            return match result {
                Ok(body) => Response::json(200, body),
                Err(Error::Limit(_)) => {
                    Response::text(413, "These files exceed the text comparison limits.")
                }
                Err(Error::Missing(_)) => Response::text(404, "Saved file revision was not found."),
                Err(Error::Invalid(message)) => Response::text(400, &message),
                Err(_) => Response::text(500, "Saved file comparison could not be verified."),
            };
        }
        if request.target.starts_with("/api/file-text?")
            || request.target.starts_with("/api/file-markdown?")
            || request.target.starts_with("/api/file-csv?")
            || request.target.starts_with("/api/file-tsv?")
        {
            let revision = match revision_query(&request.target) {
                Ok(revision) => revision,
                Err(message) => return Response::text(400, &message),
            };
            let markdown = request.target.starts_with("/api/file-markdown?");
            let file = crate::opaque::preview_text(&self.repo, revision);
            let tab_separated = request.target.starts_with("/api/file-tsv?");
            if (tab_separated || request.target.starts_with("/api/file-csv?"))
                && let Ok(text) = &file
            {
                return match csv::document(text, tab_separated) {
                    Ok(table) => Response::json(200, table),
                    Err(Error::Limit(_)) => {
                        Response::text(413, "File exceeds the table preview limits.")
                    }
                    Err(Error::Invalid(message)) => Response::text(400, &message),
                    Err(_) => Response::text(500, "Saved table could not be formatted."),
                };
            }
            if markdown && let Ok(text) = &file {
                return match markdown::document(text) {
                    Ok(nodes) => Response::json(200, nodes),
                    Err(Error::Limit(_)) => Response::text(
                        413,
                        "Markdown exceeds the formatting limits. Open the source instead.",
                    ),
                    Err(_) => Response::text(500, "Saved Markdown could not be formatted."),
                };
            }
            return match file {
                Ok(text) => Response::asset(200, "text/plain; charset=utf-8", "")
                    .with_body(text.into_bytes()),
                Err(Error::Limit(_)) => {
                    Response::text(413, "File exceeds the text preview limits.")
                }
                Err(Error::Missing(_)) => Response::text(404, "Saved file revision was not found."),
                Err(Error::Invalid(message)) => Response::text(400, &message),
                Err(_) => Response::text(500, "Saved file could not be verified."),
            };
        }
        if request.target.starts_with("/api/scene-tiles?") {
            let (revision, tile) = match scene_tile_query(&request.target) {
                Ok(query) => query,
                Err(message) => return Response::text(400, message),
            };
            return match self.scene_files.spatial(&self.repo, revision, tile) {
                Ok(Some(bytes)) if tile.is_some() => Response::scene_file(Arc::new(bytes)),
                Ok(Some(bytes)) => Response::json(200, bytes),
                Ok(None) => Response::text(404, "No saved spatial scene at this address."),
                Err(error) => {
                    Response::text(500, &format!("Cannot read the spatial scene: {error}"))
                }
            };
        }
        if request.target.starts_with("/api/scene?") {
            let (revision, level) = match revision_and_scene_level(&request.target, true) {
                Ok(query) => query,
                Err(message) => return Response::text(400, &message),
            };
            let levels: &[SceneLevel] = match level {
                SceneRequest::Auto => &[SceneLevel::Preview, SceneLevel::Detail],
                SceneRequest::Preview => &[SceneLevel::Preview],
                SceneRequest::Detail | SceneRequest::Comparison => &[SceneLevel::Detail],
            };
            for &candidate in levels {
                match self.scene_files.get(&self.repo, revision, candidate) {
                    Ok(Some(bytes)) => {
                        let name = match candidate {
                            SceneLevel::Detail => "detail",
                            SceneLevel::Preview => "preview",
                        };
                        return Response::scene_file(bytes).header("X-Bimv-Scene-Level", name);
                    }
                    Ok(None) => {}
                    Err(_) if level == SceneRequest::Auto && candidate == SceneLevel::Preview => {}
                    Err(error) => {
                        return Response::text(
                            500,
                            &format!("Cannot read the saved scene: {error}"),
                        );
                    }
                }
            }
            if level == SceneRequest::Preview {
                return Response::text(503, "No preview scene is saved for this revision.");
            }
            if (level == SceneRequest::Comparison || level == SceneRequest::Auto)
                && self.scene_provider.is_none()
            {
                match self.scene_files.spatial(&self.repo, revision, None) {
                    Ok(Some(bytes)) => {
                        return Response::json(200, bytes).header("X-Bimv-Scene-Level", "spatial");
                    }
                    Ok(None) => {}
                    Err(error) => {
                        return Response::text(
                            500,
                            &format!("Cannot read the spatial scene: {error}"),
                        );
                    }
                }
            }
            let Some(provider) = self.scene_provider.clone() else {
                return Response::text(
                    503,
                    "No format adapter can generate a scene for this revision.",
                );
            };
            return Response::scene(provider, self.repo.project(), revision)
                .header("X-Bimv-Scene-Level", "detail");
        }
        if !request.target.starts_with("/api/") {
            return Response::text(404, "Not found");
        }
        let result = match request.target.as_str() {
            "/api/project" => self.project(),
            _ if request.target.starts_with("/api/revision?") => self.revision(&request.target),
            "/api/branches" => return self.branches("/api/branches"),
            _ if request.target.starts_with("/api/branch?") => {
                return self.branch(&request.target);
            }
            _ if request.target.starts_with("/api/branches?") => {
                return self.branches(&request.target);
            }
            "/api/reviews" => self.reviews("/api/reviews"),
            _ if request.target.starts_with("/api/reviews?") => self.reviews(&request.target),
            _ if request.target.starts_with("/api/review-history?") => {
                self.review_history(&request.target)
            }
            _ if request.target.starts_with("/api/compare?") => self.compare(&request.target),
            _ if request.target.starts_with("/api/merge-bases?") => {
                self.merge_bases(&request.target)
            }
            _ if request.target.starts_with("/api/history-distance?") => {
                self.history_distance(&request.target)
            }
            _ if request.target.starts_with("/api/reference-events?") => {
                self.reference_events(&request.target)
            }
            _ if request.target.starts_with("/api/history?") => self.history(&request.target),
            _ => return Response::text(404, "Not found"),
        };
        match result {
            Ok(bytes) => Response::json(200, bytes),
            Err(message) => Response::text(400, &message),
        }
    }

    fn review_writes_available(&self) -> bimv_core::Result<bool> {
        Ok(self.allow_review_writes && self.repo.profile()? == RepositoryProfile::LocalDraft)
    }

    fn project(&self) -> Result<Vec<u8>, String> {
        let review_writes = self
            .review_writes_available()
            .map_err(|error| error.to_string())?;
        serde_json::to_vec(&serde_json::json!({
            "project": self.repo.project(),
            "write_comments": review_writes,
            "open_reviews": review_writes,
            "reference_events": self.repo.supports_ref_events().map_err(|error| error.to_string())?,
            "title": self.presentation.title.as_deref().unwrap_or("Local model project"),
            "model_name": self.presentation.model_name.as_deref().unwrap_or("Project model"),
        }))
        .map_err(|error| error.to_string())
    }

    fn revision(&self, target: &str) -> Result<Vec<u8>, String> {
        let revision = revision_query(target)?;
        let [envelope] = self
            .repo
            .bounded_revision_envelopes(&[revision], 1)
            .map_err(|error| error.to_string())?
            .try_into()
            .map_err(|_| "expected one revision envelope")?;
        #[derive(Serialize)]
        struct RevisionDetails {
            #[serde(flatten)]
            history: HistoryRow,
            opaque_file: bool,
        }

        let clock = WebClock(Instant::now());
        let mut context = OperationContext::new(
            OperationLimits {
                max_metadata_bytes: 64 << 10,
                max_duration: Duration::from_secs(3),
                ..OperationLimits::default()
            },
            &clock,
            &NeverCancelled,
        )
        .map_err(|error| error.to_string())?;
        let opaque_file = read_revision_declaration(&self.repo, revision, &mut context)
            .map_err(|error| error.to_string())?
            .is_some_and(|(_, declaration)| {
                &declaration.descriptor == OpaqueAdapter::default().descriptor()
            });
        serde_json::to_vec(&RevisionDetails {
            history: HistoryRow::new(revision, &envelope),
            opaque_file,
        })
        .map_err(|error| error.to_string())
    }

    fn branch(&self, target: &str) -> Response {
        let Some(encoded) = target.strip_prefix("/api/branch?name=") else {
            return Response::text(400, "Expected one branch name.");
        };
        if encoded.contains('&') {
            return Response::text(400, "Expected one branch name.");
        }
        let name = match percent_decode(encoded) {
            Ok(name) => name,
            Err(error) => return Response::text(400, &error),
        };
        match self.repo.try_head(&name) {
            Ok(head) => match serde_json::to_vec(&bimv_core::BranchHead { name, head }) {
                Ok(bytes) => Response::json(200, bytes),
                Err(_) => Response::text(500, "Could not encode branch reference."),
            },
            Err(Error::BranchMissing(_)) => Response::text(404, "Branch no longer exists."),
            Err(Error::StorageBusy(_)) => Response::branches_busy(),
            Err(Error::Invalid(message)) => Response::text(400, &message),
            Err(error) => {
                Response::text(500, &format!("Could not verify branch reference: {error}"))
            }
        }
    }

    fn branches(&self, target: &str) -> Response {
        let (after, limit) = match branches_query(target) {
            Ok(query) => query,
            Err(error) => return Response::text(400, &error),
        };
        match self.repo.try_branch_page(after.as_deref(), limit) {
            Ok(page) => match serde_json::to_vec(&page) {
                Ok(bytes) => Response::json(200, bytes),
                Err(_) => Response::text(500, "Could not encode branch references."),
            },
            Err(Error::StorageBusy(_)) => Response::branches_busy(),
            Err(Error::Invalid(message)) => Response::text(400, &message),
            Err(error) => {
                Response::text(500, &format!("Could not verify branch references: {error}"))
            }
        }
    }

    fn reviews(&self, target: &str) -> Result<Vec<u8>, String> {
        let (after, limit) = reviews_query(target)?;
        let page = self
            .repo
            .local_review_list(after, usize::from(limit))
            .map_err(|error| error.to_string())?;
        serde_json::to_vec(&page).map_err(|error| error.to_string())
    }

    fn review_history(&self, target: &str) -> Result<Vec<u8>, String> {
        let (review, start, limit) = review_history_query(target)?;
        let page = self
            .repo
            .local_review_history(review, start, usize::from(limit))
            .map_err(|error| error.to_string())?;
        serde_json::to_vec(&page).map_err(|error| error.to_string())
    }

    fn open_local_review(&self, body: &[u8]) -> bimv_core::Result<Vec<u8>> {
        let request: OpenReviewRequest = serde_json::from_slice(body)
            .map_err(|_| Error::Invalid("invalid review proposal request".into()))?;
        let limits = GraphLimits {
            max_duration: Duration::from_secs(3),
            ..GraphLimits::default()
        };
        let transaction = request.transaction;
        let proposal = self.review_proposal(request, limits)?;
        let receipt = self.repo.open_local_review(transaction, proposal, limits)?;
        serde_json::to_vec(&serde_json::json!({"review": transaction, "receipt": receipt}))
            .map_err(|error| Error::Storage(error.to_string()))
    }

    fn review_proposal(
        &self,
        request: OpenReviewRequest,
        limits: GraphLimits,
    ) -> bimv_core::Result<Proposal> {
        let base = match request.base {
            Some(base) => base,
            None => {
                let report = self
                    .repo
                    .merge_bases(request.source, request.destination, limits)?;
                match report.value.as_slice() {
                    [base] => *base,
                    [] => {
                        return Err(Error::Invalid(
                            "The revisions have no common ancestor.".into(),
                        ));
                    }
                    _ => return Err(Error::Invalid(
                        "The revisions have multiple merge bases. Enter an explicit base revision."
                            .into(),
                    )),
                }
            }
        };
        Ok(Proposal {
            source_branch: request.source_branch,
            source: request.source,
            destination_branch: request.destination_branch,
            destination: request.destination,
            base,
            candidate: None,
            title: request.title,
        })
    }

    fn replace_local_review(&self, body: &[u8]) -> bimv_core::Result<Vec<u8>> {
        let request: ReplaceReviewRequest = serde_json::from_slice(body)
            .map_err(|_| Error::Invalid("invalid review replacement request".into()))?;
        let limits = GraphLimits {
            max_duration: Duration::from_secs(3),
            ..GraphLimits::default()
        };
        let transaction = request.proposal.transaction;
        let proposal = self.review_proposal(request.proposal, limits)?;
        let receipt = self.repo.replace_local_review(
            &ReplacementRequest {
                review: request.review,
                expected_head: request.expected_head,
                transaction,
                replacement: request.replacement,
                proposal,
                reason: request.reason,
            },
            limits,
        )?;
        serde_json::to_vec(&receipt).map_err(|error| Error::Storage(error.to_string()))
    }

    fn close_local_review(&self, body: &[u8]) -> bimv_core::Result<Vec<u8>> {
        let request: CloseReviewRequest = serde_json::from_slice(body)
            .map_err(|_| Error::Invalid("invalid review closure request".into()))?;
        let receipt = self.repo.close_local_review(
            request.review,
            request.expected_head,
            request.transaction,
            request.reason,
        )?;
        serde_json::to_vec(&serde_json::json!({"review": request.review, "receipt": receipt}))
            .map_err(|error| Error::Storage(error.to_string()))
    }

    fn add_local_comment(&self, body: &[u8]) -> Result<Vec<u8>, String> {
        let request: LocalCommentRequest =
            serde_json::from_slice(body).map_err(|_| "invalid review comment request")?;
        let receipt = self
            .repo
            .comment_local_review(
                request.review,
                request.expected_head,
                request.transaction,
                request.anchor.unwrap_or(Anchor::Project),
                request.text,
            )
            .map_err(|error| error.to_string())?;
        serde_json::to_vec(&serde_json::json!({"review": request.review, "receipt": receipt}))
            .map_err(|error| error.to_string())
    }

    fn merge_bases(&mut self, target: &str) -> Result<Vec<u8>, String> {
        let (left, right, after) = merge_bases_query(target)?;
        let page = self
            .merge_base_cache
            .page(&self.repo, [left, right], after, 16)
            .map_err(|error| error.to_string())?;
        serde_json::to_vec(&page).map_err(|error| error.to_string())
    }

    fn compare(&self, target: &str) -> Result<Vec<u8>, String> {
        let (before, after) = comparison_query(target)?;
        crate::editor_service::compare_for_web(&self.repo, before, after)
    }

    fn history_distance(&self, target: &str) -> Result<Vec<u8>, String> {
        let (before, after) = comparison_query(target)?;
        let result = self
            .repo
            .revision_distance(before, after, GraphLimits::default())
            .map_err(|error| error.to_string())?;
        serde_json::to_vec(
            &serde_json::json!({"before":before,"after":after,"distance":result.value}),
        )
        .map_err(|error| error.to_string())
    }

    fn reference_events(&self, target: &str) -> Result<Vec<u8>, String> {
        let (after, limit) = reference_events_query(target)?;
        let (events, next) = self
            .repo
            .retained_ref_events(after, limit)
            .map_err(|error| error.to_string())?;
        serde_json::to_vec(&serde_json::json!({"events":events,"next":next}))
            .map_err(|error| error.to_string())
    }

    fn history(&mut self, target: &str) -> Result<Vec<u8>, String> {
        let (branch, offset, limit) = history_query(target)?;
        let head = match self.repo.head(&branch) {
            Ok(Some(head)) => head,
            Ok(None) => {
                self.history_index = None;
                return Err("selected branch is empty".into());
            }
            Err(error) => return Err(error.to_string()),
        };
        let cached = self
            .history_index
            .as_ref()
            .filter(|cached| cached.branch == branch && cached.tip == head);
        if cached.is_none() {
            self.history_index = None;
            let graph = self
                .repo
                .topological_log(&[head], GraphLimits::default())
                .map_err(|error| error.to_string())?;
            self.history_index = Some(HistoryIndex {
                branch: branch.clone(),
                tip: head,
                graph: Arc::new(graph),
            });
        }
        let graph = &self
            .history_index
            .as_ref()
            .expect("history index was loaded")
            .graph;
        let total = graph.value.len();
        if total > MAX_REVISION_COUNT {
            return Err("history exceeds the local web view limit".into());
        }
        if offset > total {
            return Err("history offset exceeds the revision count".into());
        }
        let end = offset.saturating_add(usize::from(limit)).min(total);
        let ids = &graph.value[offset..end];
        let envelopes = self
            .repo
            .bounded_revision_envelopes(ids, usize::from(limit))
            .map_err(|error| error.to_string())?;
        let revisions = ids
            .iter()
            .zip(envelopes)
            .map(|(&revision, envelope)| HistoryRow::new(revision, &envelope))
            .collect::<Vec<_>>();
        let response = serde_json::json!({
            "branch": branch,
            "head": head,
            "offset": offset,
            "next_offset": (end < total).then_some(end),
            "total_revisions": total,
            "graph_report": graph.report,
            "revisions": revisions,
        });
        serde_json::to_vec(&response).map_err(|error| error.to_string())
    }
}

fn read_request(stream: &mut impl Read) -> Result<Request, u16> {
    let deadline = Instant::now() + REQUEST_DEADLINE;
    let line = read_line_bounded(stream, MAX_REQUEST_LINE, deadline)?;
    let line = std::str::from_utf8(&line)
        .map_err(|_| BAD_REQUEST)?
        .trim_end_matches(['\r', '\n']);
    let mut words = line.split_ascii_whitespace();
    let method = words.next().ok_or(BAD_REQUEST)?.to_owned();
    let target = words.next().ok_or(BAD_REQUEST)?.to_owned();
    let version = words.next().ok_or(BAD_REQUEST)?;
    if words.next().is_some() || !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return Err(BAD_REQUEST);
    }
    let mut request = Request {
        method,
        target,
        host: None,
        origin: None,
        authorization: None,
        content_type: None,
        content_length: None,
        transfer_encoding: false,
        body: Vec::new(),
    };
    let mut consumed = line.len();
    let mut ended = false;
    for _ in 0..MAX_HEADERS {
        let bytes = read_line_bounded(stream, MAX_HEADER_LINE, deadline)?;
        consumed = consumed.checked_add(bytes.len()).ok_or(BAD_REQUEST)?;
        if consumed > MAX_HEADER_BYTES {
            return Err(431);
        }
        if bytes == b"\r\n" || bytes == b"\n" {
            ended = true;
            break;
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| BAD_REQUEST)?;
        let (name, value) = text
            .trim_end_matches(['\r', '\n'])
            .split_once(':')
            .ok_or(BAD_REQUEST)?;
        let value = value.trim();
        if name
            .bytes()
            .any(|byte| !byte.is_ascii_alphanumeric() && byte != b'-')
        {
            return Err(BAD_REQUEST);
        }
        match name.to_ascii_lowercase().as_str() {
            "host" => set_once(&mut request.host, value.to_owned())?,
            "origin" => set_once(&mut request.origin, value.to_owned())?,
            "authorization" => set_once(&mut request.authorization, value.to_owned())?,
            "content-type" => set_once(&mut request.content_type, value.to_owned())?,
            "content-length" => {
                let length = value.parse::<usize>().map_err(|_| BAD_REQUEST)?;
                set_once(&mut request.content_length, length)?;
            }
            "transfer-encoding" => request.transfer_encoding = true,
            _ => {}
        }
    }
    if !ended {
        return Err(431);
    }
    if request.transfer_encoding {
        return Err(BAD_REQUEST);
    }
    let body_length = request.content_length.unwrap_or(0);
    if body_length > MAX_BODY_BYTES {
        return Err(413);
    }
    request.body = read_body_bounded(stream, body_length, deadline)?;
    Ok(request)
}

fn read_body_bounded(
    reader: &mut impl Read,
    length: usize,
    deadline: Instant,
) -> Result<Vec<u8>, u16> {
    let mut body = vec![0_u8; length];
    let mut read = 0;
    while read < length {
        if Instant::now() >= deadline {
            return Err(408);
        }
        match reader.read(&mut body[read..]) {
            Ok(0) => return Err(BAD_REQUEST),
            Ok(count) => read += count,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) && Instant::now() < deadline =>
            {
                continue;
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(408);
            }
            Err(_) => return Err(BAD_REQUEST),
        }
    }
    Ok(body)
}

fn read_line_bounded(
    reader: &mut impl Read,
    limit: usize,
    deadline: Instant,
) -> Result<Vec<u8>, u16> {
    let mut output = Vec::new();
    loop {
        if Instant::now() >= deadline {
            return Err(408);
        }
        let mut byte = [0_u8; 1];
        match reader.read(&mut byte) {
            Ok(0) => {
                return if output.is_empty() {
                    Err(400)
                } else {
                    Ok(output)
                };
            }
            Ok(_) => {
                if output.len() == limit {
                    return Err(431);
                }
                output.push(byte[0]);
                if byte[0] == b'\n' {
                    return Ok(output);
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) && Instant::now() < deadline =>
            {
                continue;
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(408);
            }
            Err(_) => return Err(400),
        }
    }
}

fn set_once<T>(slot: &mut Option<T>, value: T) -> Result<(), u16> {
    if slot.replace(value).is_some() {
        return Err(400);
    }
    Ok(())
}

fn history_query(target: &str) -> Result<(String, usize, u16), String> {
    let (_, query) = target.split_once('?').ok_or("history query is missing")?;
    let mut branch = None;
    let mut offset = None;
    let mut limit = None;
    for item in query.split('&') {
        let (name, value) = item.split_once('=').ok_or("invalid history query")?;
        match name {
            "branch" if branch.is_none() => branch = Some(percent_decode(value)?),
            "offset" if offset.is_none() => {
                offset = Some(value.parse().map_err(|_| "invalid history offset")?)
            }
            "limit" if limit.is_none() => {
                limit = Some(value.parse().map_err(|_| "invalid history limit")?)
            }
            _ => return Err("unknown history query field".into()),
        }
    }
    let branch = branch.ok_or("history branch is missing")?;
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(30);
    if !(1..=MAX_HISTORY).contains(&limit) {
        return Err("history limit must be from 1 to 64".into());
    }
    if branch.is_empty() || branch.len() > 255 || branch.contains('\0') {
        return Err("invalid branch name".into());
    }
    Ok((branch, offset, limit))
}

fn reference_events_query(target: &str) -> Result<(Option<TransactionId>, u16), String> {
    let (_, query) = target
        .split_once('?')
        .ok_or("reference event query is missing")?;
    let (mut after, mut limit) = (None, None);
    for entry in query.split('&') {
        let (name, value) = entry
            .split_once('=')
            .ok_or("invalid reference event query")?;
        match name {
            "after" if after.is_none() => {
                after = Some(value.parse().map_err(|_| "invalid event cursor")?);
            }
            "limit" if limit.is_none() => {
                limit = Some(value.parse().map_err(|_| "invalid event page size")?);
            }
            _ => return Err("unknown reference event query field".into()),
        }
    }
    let limit = limit.unwrap_or(30);
    if !(1..=MAX_RETAINED_REF_EVENT_ROWS).contains(&limit) {
        return Err("reference event limit must be from 1 to 64".into());
    }
    Ok((after, limit))
}

fn review_history_query(target: &str) -> Result<(TransactionId, Option<ContentId>, u16), String> {
    let (_, query) = target
        .split_once('?')
        .ok_or("review history query is missing")?;
    let mut review = None;
    let mut start = None;
    let mut limit = None;
    for item in query.split('&') {
        let (name, value) = item.split_once('=').ok_or("invalid review history query")?;
        match name {
            "review" if review.is_none() => {
                review = Some(value.parse().map_err(|_| "invalid review ID")?)
            }
            "start" if start.is_none() => {
                start = Some(value.parse().map_err(|_| "invalid review history cursor")?)
            }
            "limit" if limit.is_none() => {
                limit = Some(value.parse().map_err(|_| "invalid review history limit")?)
            }
            _ => return Err("unknown review history query field".into()),
        }
    }
    let review = review.ok_or("review ID is missing")?;
    let limit = limit.unwrap_or(30);
    if !(1..=MAX_HISTORY).contains(&limit) {
        return Err("review history limit must be from 1 to 64".into());
    }
    Ok((review, start, limit))
}

fn merge_bases_query(target: &str) -> Result<(ContentId, ContentId, Option<ContentId>), String> {
    let (_, query) = target
        .split_once('?')
        .ok_or("merge bases query is missing")?;
    let (mut left, mut right, mut after) = (None, None, None);
    for item in query.split('&') {
        let (name, value) = item.split_once('=').ok_or("invalid merge bases query")?;
        let slot = match name {
            "left" if left.is_none() => &mut left,
            "right" if right.is_none() => &mut right,
            "after" if after.is_none() => &mut after,
            _ => return Err("unknown or duplicate merge bases query field".into()),
        };
        *slot = Some(
            value
                .parse()
                .map_err(|_| "invalid merge bases revision or cursor")?,
        );
    }
    Ok((
        left.ok_or("left revision is missing")?,
        right.ok_or("right revision is missing")?,
        after,
    ))
}

fn comparison_query(target: &str) -> Result<(ContentId, ContentId), String> {
    let (_, query) = target
        .split_once('?')
        .ok_or("comparison query is missing")?;
    let mut before = None;
    let mut after = None;
    for item in query.split('&') {
        let (name, value) = item.split_once('=').ok_or("invalid comparison query")?;
        match name {
            "before" if before.is_none() => {
                before = Some(value.parse().map_err(|_| "invalid before revision")?)
            }
            "after" if after.is_none() => {
                after = Some(value.parse().map_err(|_| "invalid after revision")?)
            }
            _ => return Err("unknown or duplicate comparison query field".into()),
        }
    }
    Ok((
        before.ok_or("before revision is missing")?,
        after.ok_or("after revision is missing")?,
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SceneRequest {
    Comparison,
    Detail,
    Preview,
    Auto,
}

fn scene_tile_query(target: &str) -> Result<(ContentId, Option<ContentId>), &'static str> {
    let (_, query) = target.split_once('?').ok_or("revision is missing")?;
    let mut revision = None;
    let mut tile = None;
    for item in query.split('&') {
        let (name, value) = item.split_once('=').ok_or("invalid spatial scene query")?;
        match name {
            "revision" if revision.is_none() => {
                revision = Some(value.parse().map_err(|_| "invalid revision identifier")?);
            }
            "tile" if tile.is_none() => {
                tile = Some(value.parse().map_err(|_| "invalid tile identifier")?);
            }
            _ => return Err("unknown or duplicate spatial scene query field"),
        }
    }
    Ok((revision.ok_or("revision is missing")?, tile))
}

fn revision_query(target: &str) -> Result<ContentId, String> {
    revision_and_scene_level(target, false).map(|(revision, _)| revision)
}

fn revision_and_scene_level(
    target: &str,
    scene: bool,
) -> Result<(ContentId, SceneRequest), String> {
    let (_, query) = target.split_once('?').ok_or("revision is missing")?;
    let mut revision = None;
    let mut level = None;
    for item in query.split('&') {
        let (name, value) = item.split_once('=').ok_or("invalid revision query")?;
        match name {
            "revision" if revision.is_none() => {
                revision = Some(value.parse().map_err(|_| "invalid revision identifier")?)
            }
            "level" if scene && level.is_none() => {
                level = Some(match value {
                    "comparison" => SceneRequest::Comparison,
                    "detail" => SceneRequest::Detail,
                    "preview" => SceneRequest::Preview,
                    "auto" => SceneRequest::Auto,
                    _ => return Err("unsupported scene level".into()),
                });
            }
            _ => return Err("unknown or duplicate revision query field".into()),
        }
    }
    Ok((
        revision.ok_or("revision is missing")?,
        level.unwrap_or(SceneRequest::Detail),
    ))
}

fn reviews_query(target: &str) -> Result<(Option<TransactionId>, u16), String> {
    let Some((_, query)) = target.split_once('?') else {
        return Ok((None, MAX_REVIEW_PAGE));
    };
    let mut after = None;
    let mut limit = None;
    for item in query.split('&') {
        let (name, value) = item.split_once('=').ok_or("invalid reviews query")?;
        match name {
            "after" if after.is_none() => {
                after = Some(value.parse().map_err(|_| "invalid review cursor")?)
            }
            "limit" if limit.is_none() => {
                limit = Some(value.parse().map_err(|_| "invalid review page limit")?)
            }
            _ => return Err("unknown reviews query field".into()),
        }
    }
    let limit = limit.unwrap_or(MAX_REVIEW_PAGE);
    if !(1..=MAX_REVIEW_PAGE).contains(&limit) {
        return Err("review page limit must be from 1 to 50".into());
    }
    Ok((after, limit))
}

fn branches_query(target: &str) -> Result<(Option<String>, u16), String> {
    let Some((_, query)) = target.split_once('?') else {
        return Ok((None, MAX_BRANCH_PAGE));
    };
    let mut after = None;
    let mut limit = None;
    for item in query.split('&') {
        let (name, value) = item.split_once('=').ok_or("invalid branches query")?;
        match name {
            "after" if after.is_none() => after = Some(percent_decode(value)?),
            "limit" if limit.is_none() => {
                limit = Some(value.parse().map_err(|_| "invalid branch page limit")?)
            }
            _ => return Err("unknown branches query field".into()),
        }
    }
    let limit = limit.unwrap_or(MAX_BRANCH_PAGE);
    if !(1..=MAX_BRANCH_PAGE).contains(&limit) {
        return Err("branch page limit must be from 1 to 64".into());
    }
    Ok((after, limit))
}

fn percent_decode(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                output.push(b' ');
                index += 1;
            }
            b'%' => {
                if index + 2 >= bytes.len() {
                    return Err("invalid branch encoding".into());
                }
                let high = hex_digit(bytes[index + 1]).ok_or("invalid branch encoding")?;
                let low = hex_digit(bytes[index + 2]).ok_or("invalid branch encoding")?;
                output.push((high << 4) | low);
                index += 3;
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(output).map_err(|_| "branch is not valid UTF-8".into())
}

fn hex_digit(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

fn constant_time_eq(actual: &[u8], expected: &[u8]) -> bool {
    let mut difference = actual.len() ^ expected.len();
    for index in 0..actual.len().max(expected.len()) {
        difference |= usize::from(
            actual.get(index).copied().unwrap_or(0) ^ expected.get(index).copied().unwrap_or(0),
        );
    }
    difference == 0
}

fn shared_asset(target: &str) -> Option<Response> {
    let javascript = "text/javascript; charset=utf-8";
    let (content_type, body) = match target {
        "/app.js" => (javascript, include_str!("webui/app.js")),
        "/scene_diff.js" => (javascript, include_str!("webui/scene_diff.js")),
        "/model_viewer.js" => (javascript, include_str!("webui/model_viewer.js")),
        "/profile.js" => (javascript, include_str!("webui/profile.js")),
        "/profile.css" => ("text/css; charset=utf-8", include_str!("webui/profile.css")),
        "/style.css" => ("text/css; charset=utf-8", include_str!("webui/style.css")),
        _ => return None,
    };
    Some(Response::asset(200, content_type, body))
}

fn validate_request(session: &WebSession, request: &Request) -> Result<(), (u16, &'static str)> {
    if request.target.len() > MAX_TARGET {
        return Err((414, "Request target too long"));
    }
    let bytes = request.target.as_bytes();
    if !request.target.starts_with('/')
        || request.target.starts_with("//")
        || bytes
            .iter()
            .any(|byte| *byte <= 0x20 || *byte >= 0x7f || *byte == b'#' || *byte == b'\\')
    {
        return Err((400, "Invalid request target"));
    }
    if request.host.as_deref() != Some(session.host.as_str()) {
        return Err((421, "Misdirected request"));
    }
    if request.transfer_encoding
        || request.body.len() > MAX_BODY_BYTES
        || request.content_length.unwrap_or(0) != request.body.len()
        || request.method == "GET" && !request.body.is_empty()
    {
        return Err((400, "Invalid request body"));
    }
    let api = request.target.starts_with("/api/")
        || request
            .target
            .strip_prefix("/r/")
            .and_then(|route| route.split_once('/'))
            .is_some_and(|(_, tail)| tail.starts_with("api/"));
    if !api {
        if request.method != "GET" {
            return Err((405, "Method not allowed"));
        }
        return Ok(());
    }
    let expected_origin = format!("http://{}", session.host);
    let expected_authorization = format!("Bearer {}", hex::encode(session.token));
    if request
        .origin
        .as_deref()
        .is_some_and(|origin| origin != expected_origin.as_str())
        || !request.authorization.as_deref().is_some_and(|value| {
            constant_time_eq(value.as_bytes(), expected_authorization.as_bytes())
        })
    {
        return Err((403, "Local web session authorization required"));
    }
    if request.method == "POST"
        && (request.origin.as_deref() != Some(expected_origin.as_str())
            || request.content_type.as_deref() != Some("application/json")
            || request.content_length.unwrap_or(0) == 0)
    {
        return Err((400, "Local JSON request required"));
    }
    Ok(())
}

fn accept_peer(address: SocketAddr) -> bool {
    address.ip().is_loopback()
}

struct Response {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    extra_headers: Vec<(&'static str, String)>,
    scene: Option<SceneResponse>,
    scene_file: Option<Arc<Vec<u8>>>,
    attachment: Option<(std::fs::File, usize)>,
}

struct SceneResponse {
    provider: Arc<dyn SceneProvider>,
    project: ProjectId,
    revision: ContentId,
}

impl Response {
    fn asset(status: u16, content_type: &'static str, body: &str) -> Self {
        Self {
            status,
            content_type,
            body: body.as_bytes().to_vec(),
            extra_headers: Vec::new(),
            scene: None,
            scene_file: None,
            attachment: None,
        }
    }
    fn branches_busy() -> Self {
        Self::text(503, "Branch references are briefly unavailable.").header("Retry-After", "1")
    }
    fn json(status: u16, body: Vec<u8>) -> Self {
        Self::asset(status, "application/json; charset=utf-8", "").with_body(body)
    }
    fn text(status: u16, body: &str) -> Self {
        Self::asset(status, "text/plain; charset=utf-8", body)
    }
    fn with_body(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }
    fn header(mut self, name: &'static str, value: &str) -> Self {
        self.extra_headers.push((name, value.to_owned()));
        self
    }
    fn scene(provider: Arc<dyn SceneProvider>, project: ProjectId, revision: ContentId) -> Self {
        Self {
            status: 200,
            content_type: "application/vnd.bimv.scene; version=1",
            body: Vec::new(),
            extra_headers: Vec::new(),
            scene_file: None,
            attachment: None,
            scene: Some(SceneResponse {
                provider,
                project,
                revision,
            }),
        }
    }
    fn scene_file(bytes: Arc<Vec<u8>>) -> Self {
        let version = bytes.get(4..6);
        let content_type = if version == Some(&SCENE_WIRE_GROUPED_VERSION.to_be_bytes()) {
            "application/vnd.bimv.scene; version=3"
        } else if version == Some(&SCENE_WIRE_PRESENTATION_VERSION.to_be_bytes()) {
            "application/vnd.bimv.scene; version=2"
        } else {
            "application/vnd.bimv.scene; version=1"
        };
        let mut response = Self::asset(200, content_type, "");
        response.scene_file = Some(bytes);
        response
    }
}

fn write_response<W: Write>(stream: &mut W, response: Response) -> io::Result<()> {
    let body = response.scene_file.as_deref().unwrap_or(&response.body);
    let reason = match response.status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        414 => "URI Too Long",
        421 => "Misdirected Request",
        503 => "Service Unavailable",
        431 => "Request Header Fields Too Large",
        _ => "Internal Server Error",
    };
    write!(
        stream,
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'self'; connect-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'\r\n",
        response.status, reason, response.content_type
    )?;
    if response.scene.is_some() {
        stream.write_all(b"Transfer-Encoding: chunked\r\n")?;
    } else {
        let length = response
            .attachment
            .as_ref()
            .map_or(body.len(), |(_, length)| *length);
        write!(stream, "Content-Length: {length}\r\n")?;
    }
    for (name, value) in response.extra_headers {
        write!(stream, "{name}: {value}\r\n")?;
    }
    stream.write_all(b"\r\n")?;
    if let Some(scene) = response.scene {
        let limits = SceneLimits::default();
        let operation_limits = OperationLimits {
            max_output_bytes: limits.max_scene_bytes,
            max_duration: SCENE_WRITE_TIMEOUT,
            ..OperationLimits::default()
        };
        let clock = WebClock(Instant::now());
        let mut context = OperationContext::new(operation_limits, &clock, &NeverCancelled)
            .map_err(|error| io::Error::other(error.to_string()))?;
        let mut writer = HttpChunkedWriter::new(stream);
        write_scene(
            scene.provider.as_ref(),
            scene.project,
            scene.revision,
            &mut writer,
            limits,
            &mut context,
        )
        .map_err(|error| io::Error::other(error.to_string()))?;
        writer.finish().map(|_| ())
    } else if let Some((mut file, length)) = response.attachment {
        if io::copy(&mut file, stream)? != length as u64 {
            return Err(io::Error::other("verified attachment length changed"));
        }
        stream.flush()
    } else {
        stream.write_all(body)?;
        stream.flush()
    }
}

struct WebClock(Instant);

impl Clock for WebClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

struct HttpChunkedWriter<W> {
    stream: W,
    buffer: [u8; SCENE_HTTP_BUFFER_BYTES],
    used: usize,
}

impl<W: Write> HttpChunkedWriter<W> {
    fn new(stream: W) -> Self {
        Self {
            stream,
            buffer: [0; SCENE_HTTP_BUFFER_BYTES],
            used: 0,
        }
    }

    fn flush_chunk(&mut self) -> io::Result<()> {
        if self.used == 0 {
            return Ok(());
        }
        write!(self.stream, "{:X}\r\n", self.used)?;
        self.stream.write_all(&self.buffer[..self.used])?;
        self.stream.write_all(b"\r\n")?;
        self.used = 0;
        Ok(())
    }

    fn finish(mut self) -> io::Result<W> {
        self.flush_chunk()?;
        self.stream.write_all(b"0\r\n\r\n")?;
        self.stream.flush()?;
        Ok(self.stream)
    }
}

impl<W: Write> Write for HttpChunkedWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut written = 0;
        while written < data.len() {
            let count = (self.buffer.len() - self.used).min(data.len() - written);
            self.buffer[self.used..self.used + count]
                .copy_from_slice(&data[written..written + count]);
            self.used += count;
            written += count;
            if self.used == self.buffer.len() {
                self.flush_chunk()?;
            }
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_chunk()?;
        self.stream.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bimv_core::adapter::scene::{
        Bounds3, GeometryCoverage, IdentityCoverage, SCENE_PROTOCOL_VERSION, SceneDescriptor,
        SceneObjectRef, SceneSink,
    };
    use std::io::{BufReader, Cursor};

    struct OneTriangleScene {
        fail_during_stream: bool,
        adapter_declaration: Option<ContentId>,
    }

    impl SceneProvider for OneTriangleScene {
        fn describe_scene(
            &self,
            project: ProjectId,
            revision: ContentId,
            _: &mut OperationContext<'_>,
        ) -> bimv_core::Result<SceneDescriptor> {
            Ok(SceneDescriptor {
                protocol_version: SCENE_PROTOCOL_VERSION,
                project,
                revision,
                adapter_declaration: self
                    .adapter_declaration
                    .unwrap_or_else(|| ContentId::hash(b"test adapter")),
                scene_id: ContentId::hash(b"test scene"),
                generator_id: "it.bimopen.versions.web-test".into(),
                generator_version: "1".into(),
                coordinate_system: "test-world".into(),
                units: "m".into(),
                geometry_scope: "whole_model".into(),
                bounds: Bounds3 {
                    min: [0.0, 0.0, 0.0],
                    max: [1.0, 1.0, 1.0],
                },
                object_count: 1,
                identity_coverage: IdentityCoverage::Permanent,
                geometry_coverage: GeometryCoverage::Complete,
            })
        }

        fn stream_scene(
            &self,
            _: &SceneDescriptor,
            sink: &mut dyn SceneSink,
            cx: &mut OperationContext<'_>,
        ) -> bimv_core::Result<()> {
            if self.fail_during_stream {
                return Err(bimv_core::Error::Invalid(
                    "test provider stream failure".into(),
                ));
            }
            let vertices = [[0.0_f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 1.0]];
            let indices = [0_u32, 1, 2];
            sink.object(
                SceneObjectRef {
                    object_key: b"wall-1",
                    label: "South wall",
                    color_rgba: [48, 132, 210, 255],
                    vertices: &vertices,
                    indices: &indices,
                },
                cx,
            )
        }
    }

    #[test]
    fn branch_query_decodes_names_and_enforces_bounded_pages() {
        assert_eq!(
            history_query("/api/history?branch=discipline%2Farchitecture&offset=2&limit=10")
                .unwrap(),
            ("discipline/architecture".into(), 2, 10)
        );
        assert!(history_query("/api/history?branch=main&limit=65").is_err());
        assert!(history_query("/api/history?branch=%GG").is_err());
        assert!(history_query("/api/history?branch=main&other=1").is_err());
        assert!(history_query("/api/history?branch=main&offset=0&offset=1").is_err());
        assert!(history_query("/api/history?branch=main&limit=1&limit=2").is_err());
    }

    #[test]
    fn scene_query_requires_one_exact_revision() {
        let revision = ContentId::hash(b"scene revision");
        assert_eq!(
            revision_query(&format!("/api/scene?revision={revision}")).unwrap(),
            revision
        );
        assert!(revision_query("/api/scene").is_err());
        assert!(
            revision_query(&format!(
                "/api/scene?revision={revision}&revision={revision}"
            ))
            .is_err()
        );
        assert!(revision_query(&format!("/api/scene?revision={revision}&project=other")).is_err());
        assert!(revision_query("/api/scene?revision=not-a-content-id").is_err());
    }

    #[test]
    fn scene_http_writer_emits_bounded_valid_chunks_and_terminal_marker() {
        let payload = vec![0x5a; SCENE_HTTP_BUFFER_BYTES + 17];
        let mut writer = HttpChunkedWriter::new(Cursor::new(Vec::new()));
        writer.write_all(&payload).unwrap();
        let encoded = writer.finish().unwrap().into_inner();
        let mut cursor = Cursor::new(encoded);
        let mut decoded = Vec::new();
        loop {
            let mut line = Vec::new();
            loop {
                let mut byte = [0; 1];
                cursor.read_exact(&mut byte).unwrap();
                line.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            let size =
                usize::from_str_radix(std::str::from_utf8(&line).unwrap().trim(), 16).unwrap();
            if size == 0 {
                let mut ending = [0; 2];
                cursor.read_exact(&mut ending).unwrap();
                assert_eq!(&ending, b"\r\n");
                break;
            }
            let start = decoded.len();
            decoded.resize(start + size, 0);
            cursor.read_exact(&mut decoded[start..]).unwrap();
            let mut ending = [0; 2];
            cursor.read_exact(&mut ending).unwrap();
            assert_eq!(&ending, b"\r\n");
            assert!(size <= SCENE_HTTP_BUFFER_BYTES);
        }
        assert_eq!(decoded, payload);
        assert_eq!(cursor.position(), cursor.get_ref().len() as u64);
    }

    #[test]
    fn scene_response_streams_a_complete_revision_bound_scene() {
        let project = ProjectId::from_bytes([32; 16]);
        let revision = ContentId::hash(b"selected revision");
        let provider: Arc<dyn SceneProvider> = Arc::new(OneTriangleScene {
            fail_during_stream: false,
            adapter_declaration: None,
        });
        let response = Response::scene(provider, project, revision);
        let mut output = Cursor::new(Vec::new());
        write_response(&mut output, response).unwrap();
        let bytes = output.into_inner();
        let response = String::from_utf8_lossy(&bytes);
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(response.contains("Transfer-Encoding: chunked\r\n"));
        assert!(!response.contains("Content-Length:"));
        assert!(bytes.windows(4).any(|window| window == b"GBSC"));
        assert!(bytes.ends_with(b"0\r\n\r\n"));
    }

    #[test]
    fn failed_scene_provider_does_not_send_a_successful_http_terminator() {
        let project = ProjectId::from_bytes([32; 16]);
        let revision = ContentId::hash(b"selected revision");
        let provider: Arc<dyn SceneProvider> = Arc::new(OneTriangleScene {
            fail_during_stream: true,
            adapter_declaration: None,
        });
        let mut output = Cursor::new(Vec::new());
        assert!(write_response(&mut output, Response::scene(provider, project, revision)).is_err());
        let bytes = output.into_inner();
        assert!(bytes.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(bytes.ends_with(b"\r\n\r\n"));
        assert!(!bytes.ends_with(b"0\r\n\r\n"));
    }

    #[test]
    fn attached_scenes_require_exact_retained_declaration_and_local_authorization() {
        use bimv_core::{
            Change, CommitRequest,
            adapter::{AdapterDeclaration, ModelAdapter, codec, opaque::OpaqueAdapter},
        };
        let directory = tempfile::tempdir().unwrap();
        let project = ProjectId::from_bytes([32; 16]);
        let repo_path = directory.path().join("repo");
        let repo = Repository::create(&repo_path, project).unwrap();
        let clock = WebClock(Instant::now());
        let mut cx =
            OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled).unwrap();
        let manifest = codec::encode_declaration(
            &AdapterDeclaration {
                project,
                lineage: Vec::new(),
                descriptor: OpaqueAdapter::default().descriptor().clone(),
            },
            &mut cx,
        )
        .unwrap();
        let commitment = ContentId::hash(&manifest);
        let revision = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([8; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: codec::manifest_id(),
                    expected: None,
                    value: Some(manifest),
                }],
                message: "Local scene test".into(),
            })
            .unwrap()
            .revision;

        let render = |declaration| {
            let mut bytes = Vec::new();
            let mut cx =
                OperationContext::new(OperationLimits::default(), &clock, &NeverCancelled).unwrap();
            write_scene(
                &OneTriangleScene {
                    fail_during_stream: false,
                    adapter_declaration: Some(declaration),
                },
                project,
                revision,
                &mut bytes,
                SceneLimits::default(),
                &mut cx,
            )
            .unwrap();
            bytes
        };
        let path = directory.path().join("model.gbsc");
        std::fs::write(&path, render(ContentId::hash(b"foreign declaration"))).unwrap();
        assert!(LocalScenes::load(&repo, std::slice::from_ref(&path)).is_err());
        let scene = render(commitment);
        std::fs::write(&path, &scene).unwrap();
        assert!(LocalScenes::load(&repo, &[path.clone(), path.clone()]).is_err());
        LocalScenes::load(&repo, std::slice::from_ref(&path))
            .unwrap()
            .use_archive(&repo_path, true)
            .unwrap();
        LocalScenes::load(&repo, std::slice::from_ref(&path))
            .unwrap()
            .use_archive(&repo_path, true)
            .unwrap();
        drop(repo);
        crate::scenes::run(crate::scenes::SceneCommand::Attach {
            path: repo_path.clone(),
            revision,
            input: path,
            level: SceneLevel::Preview,
        })
        .unwrap();
        let tile = directory.path().join("region.gbsc");
        let tile_bytes = {
            use bimv_bimopen::scene_input::HostSceneInput;
            let source = HostSceneInput::from_plugin_queries(
                br#"[{"id":7,"uid":"01010101010101010101010101010101","category":"Walls","name":"Wall"}]"#,
                br#"[{"id":7,"category":"Walls","material":"Brick","color":[1,0,0,1],"tris":[0,0,0,1,0,0,0,1,0]}]"#,
                SceneLimits::default(),
                &mut cx,
            ).unwrap();
            let mut descriptor = OneTriangleScene {
                fail_during_stream: false,
                adapter_declaration: Some(commitment),
            }
            .describe_scene(project, revision, &mut cx)
            .unwrap();
            descriptor.identity_coverage = IdentityCoverage::RepresentationOnly;
            let mut bytes = Vec::new();
            source
                .write_wire_region(
                    descriptor,
                    Default::default(),
                    Bounds3 {
                        min: [0.; 3],
                        max: [1.; 3],
                    },
                    &mut bytes,
                    SceneLimits::default(),
                    &mut cx,
                )
                .unwrap();
            std::fs::write(&tile, &bytes).unwrap();
            bytes
        };
        crate::scenes::run(crate::scenes::SceneCommand::AttachTiles {
            path: repo_path.clone(),
            revision,
            tile: vec![tile],
        })
        .unwrap();
        let repo = Repository::open(&repo_path).unwrap();
        let scene_files = LocalScenes::load(&repo, &[])
            .unwrap()
            .use_archive(&repo_path, false)
            .unwrap();
        let mut service = WebService {
            repo: Arc::new(repo),
            session: WebSession {
                host: "127.0.0.1:1234".into(),
                token: [8; 32],
            },
            presentation: ProjectPresentation::default(),
            scene_files,
            history_index: None,
            merge_base_cache: Default::default(),
            scene_provider: None,
            allow_review_writes: true,
        };
        let mut request = read_request(&mut Cursor::new(format!(
            "GET /api/scene?revision={revision} HTTP/1.1\r\nHost: 127.0.0.1:1234\r\n\r\n"
        )))
        .ok()
        .unwrap();
        assert_eq!(service.respond(&request).status, 403);
        request.target = format!("/api/scene-tiles?revision={revision}");
        assert_eq!(service.respond(&request).status, 403);
        request.authorization = Some(format!("Bearer {}", hex::encode([8; 32])));
        assert_eq!(service.respond(&request).status, 200);
        let digest = ContentId::hash(&tile_bytes);
        let tile_route = format!("/api/scene-tiles?revision={revision}&tile={digest}");
        request.target = tile_route.clone();
        let mut tile_response = Vec::new();
        write_response(&mut tile_response, service.respond(&request)).unwrap();
        assert!(tile_response.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(
            tile_response
                .windows(b"Content-Type: application/vnd.bimv.scene; version=3".len())
                .any(|value| value == b"Content-Type: application/vnd.bimv.scene; version=3")
        );
        assert!(tile_response.ends_with(&tile_bytes));
        request.target = format!(
            "/api/scene-tiles?revision={revision}&tile={}",
            ContentId::hash(b"missing tile")
        );
        assert_eq!(service.respond(&request).status, 404);
        std::fs::write(
            repo_path
                .join("scenes")
                .join("spatial")
                .join(revision.to_string())
                .join(format!("{digest}.gbsc")),
            b"corrupt",
        )
        .unwrap();
        request.target = tile_route;
        assert_eq!(service.respond(&request).status, 500);
        request.target = format!("/api/scene?revision={revision}");
        let mut response = Vec::new();
        write_response(&mut response, service.respond(&request)).unwrap();
        assert!(response.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(response.ends_with(&scene));
        let level = |response: Response| {
            assert_eq!(response.status, 200);
            response
                .extra_headers
                .into_iter()
                .find(|(name, _)| *name == "X-Bimv-Scene-Level")
                .unwrap()
                .1
        };
        assert_eq!(level(service.respond(&request)), "detail");
        request.target = format!("/api/scene?level=auto&revision={revision}");
        assert_eq!(level(service.respond(&request)), "preview");
        request.target = format!("/api/scene?level=comparison&revision={revision}");
        assert_eq!(level(service.respond(&request)), "detail");
        request.target = format!("/api/scene?level=auto&revision={revision}");
        std::fs::write(
            repo_path
                .join("scenes")
                .join(format!("{revision}.preview.gbsc")),
            b"corrupt",
        )
        .unwrap();
        assert_eq!(level(service.respond(&request)), "detail");
        request.target = format!("/api/scene?revision={revision}&level=preview");
        assert_eq!(service.respond(&request).status, 500);
        request.target = format!("/api/scene?revision={revision}");
        std::fs::write(
            repo_path.join("scenes").join(format!("{revision}.gbsc")),
            b"corrupt",
        )
        .unwrap();
        assert_eq!(service.respond(&request).status, 500);
        request.target = format!("/api/scene?revision={}", ContentId::hash(b"other revision"));
        assert_eq!(service.respond(&request).status, 503);
        for suffix in ["gbsc", "preview.gbsc"] {
            std::fs::remove_file(
                repo_path
                    .join("scenes")
                    .join(format!("{revision}.{suffix}")),
            )
            .unwrap();
        }
        std::fs::write(
            repo_path
                .join("scenes")
                .join("spatial")
                .join(revision.to_string())
                .join(format!("{digest}.gbsc")),
            tile_bytes,
        )
        .unwrap();
        request.target = format!("/api/scene?level=auto&revision={revision}");
        assert_eq!(level(service.respond(&request)), "spatial");
        request.target = format!("/api/scene?level=comparison&revision={revision}");
        assert_eq!(level(service.respond(&request)), "spatial");
        request.target = format!("/api/scene?revision={revision}");
        assert_eq!(service.respond(&request).status, 503);
    }

    #[test]
    fn review_history_query_accepts_exact_ids_and_rejects_unbounded_or_ambiguous_pages() {
        let review = TransactionId::from_bytes([71; 16]);
        let cursor = ContentId::hash(b"review event");
        let target = format!("/api/review-history?review={review}&start={cursor}&limit=12");
        assert_eq!(
            review_history_query(&target).unwrap(),
            (review, Some(cursor), 12)
        );
        assert_eq!(
            review_history_query(&format!("/api/review-history?review={review}")).unwrap(),
            (review, None, 30)
        );
        assert!(
            review_history_query(&format!("/api/review-history?review={review}&limit=65")).is_err()
        );
        assert!(
            review_history_query(&format!(
                "/api/review-history?review={review}&review={review}"
            ))
            .is_err()
        );
        assert!(
            review_history_query(&format!(
                "/api/review-history?review={review}&start=not-a-content-id"
            ))
            .is_err()
        );
    }

    #[test]
    fn merge_base_query_binds_both_endpoints_and_the_cursor() {
        let left = ContentId::hash(b"left");
        let right = ContentId::hash(b"right");
        let cursor = ContentId::hash(b"cursor");
        let target = format!("/api/merge-bases?left={left}&right={right}&after={cursor}");
        assert_eq!(
            merge_bases_query(&target).unwrap(),
            (left, right, Some(cursor))
        );
        assert!(merge_bases_query(&format!("{target}&left={left}")).is_err());
        assert!(merge_bases_query(&format!("{target}&limit=99")).is_err());
        assert!(
            merge_bases_query(&format!(
                "/api/merge-bases?left={left}&right={right}&after=bad"
            ))
            .is_err()
        );
    }

    #[test]
    fn comparison_query_requires_two_exact_unique_revision_ids() {
        let before = ContentId::hash(b"before");
        let after = ContentId::hash(b"after");
        assert_eq!(
            comparison_query(&format!("/api/compare?before={before}&after={after}")).unwrap(),
            (before, after)
        );
        assert!(
            comparison_query(&format!(
                "/api/compare?before={before}&before={before}&after={after}"
            ))
            .is_err()
        );
        assert!(comparison_query(&format!("/api/compare?before={before}&after=invalid")).is_err());
        assert!(comparison_query(&format!("/api/compare?before={before}&other={after}")).is_err());
        assert!(comparison_query("/api/compare?before=one").is_err());
    }

    #[test]
    fn reviews_query_uses_bounded_name_ordered_pages() {
        let after = TransactionId::from_bytes([72; 16]);
        assert_eq!(reviews_query("/api/reviews").unwrap(), (None, 50));
        assert_eq!(
            reviews_query(&format!("/api/reviews?after={after}&limit=12")).unwrap(),
            (Some(after), 12)
        );
        assert!(reviews_query("/api/reviews?limit=51").is_err());
        assert!(reviews_query(&format!("/api/reviews?after={after}&after={after}")).is_err());
        assert!(reviews_query("/api/reviews?other=value").is_err());
    }

    #[test]
    fn branches_query_decodes_name_cursors_and_enforces_bounded_pages() {
        assert_eq!(branches_query("/api/branches").unwrap(), (None, 64));
        assert_eq!(
            branches_query("/api/branches?after=discipline%2Farchitecture&limit=12").unwrap(),
            (Some("discipline/architecture".into()), 12)
        );
        assert!(branches_query("/api/branches?after=%GG").is_err());
        assert!(branches_query("/api/branches?limit=65").is_err());
        assert!(branches_query("/api/branches?after=main&after=main").is_err());
    }

    #[test]
    fn bearer_comparison_accepts_exact_length_and_rejects_mismatch() {
        assert!(constant_time_eq(b"Bearer abc", b"Bearer abc"));
        assert!(!constant_time_eq(b"Bearer abC", b"Bearer abc"));
        assert!(!constant_time_eq(b"Bearer abc", b"Bearer abc "));
    }

    #[test]
    fn request_parser_refuses_duplicate_security_headers_and_oversize_lines() {
        let bytes = b"GET /api/branches HTTP/1.1\r\nHost: 127.0.0.1:1234\r\nHost: evil\r\n\r\n";
        assert!(read_request(&mut Cursor::new(bytes)).is_err());
        let mut reader = BufReader::new(bytes.as_slice());
        assert_eq!(
            read_line_bounded(&mut reader, 4, Instant::now() + REQUEST_DEADLINE),
            Err(431)
        );
    }

    #[test]
    fn request_parser_bounds_json_bodies_and_rejects_truncation() {
        let body = b"{}";
        let request = format!(
            "POST /api/review-comment HTTP/1.1\r\nHost: 127.0.0.1:1234\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let mut bytes = request.into_bytes();
        bytes.extend_from_slice(body);
        assert_eq!(read_request(&mut Cursor::new(bytes)).unwrap().body, body);

        let oversized = format!(
            "POST /api/review-comment HTTP/1.1\r\nHost: 127.0.0.1:1234\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        assert_eq!(
            read_request(&mut Cursor::new(oversized)).err().unwrap(),
            413
        );

        let truncated = b"POST /api/review-comment HTTP/1.1\r\nHost: 127.0.0.1:1234\r\nContent-Length: 2\r\n\r\n{";
        assert_eq!(
            read_request(&mut Cursor::new(truncated)).err().unwrap(),
            400
        );
    }

    #[test]
    fn api_requests_require_exact_origin_token_and_host() {
        let session = WebSession {
            host: "127.0.0.1:1234".into(),
            token: [7; 32],
        };
        let valid = Request {
            method: "GET".into(),
            target: "/api/branches".into(),
            host: Some(session.host.clone()),
            origin: Some(format!("http://{}", session.host)),
            authorization: Some(format!("Bearer {}", hex::encode(session.token))),
            content_type: None,
            content_length: None,
            transfer_encoding: false,
            body: Vec::new(),
        };
        assert!(validate_request(&session, &valid).is_ok());
        let mut no_origin = valid.clone();
        no_origin.origin = None;
        assert!(validate_request(&session, &no_origin).is_ok());

        let mut changed = valid.clone();
        changed.origin = Some("http://localhost:1234".into());
        assert_eq!(validate_request(&session, &changed).unwrap_err().0, 403);
        let mut changed = valid.clone();
        changed.authorization = None;
        assert_eq!(validate_request(&session, &changed).unwrap_err().0, 403);
        let mut changed = valid.clone();
        changed.authorization = Some(format!("Bearer {}0", hex::encode(session.token)));
        assert_eq!(validate_request(&session, &changed).unwrap_err().0, 403);
        let mut changed = valid.clone();
        changed.host = Some("evil.example".into());
        assert_eq!(validate_request(&session, &changed).unwrap_err().0, 421);
        let mut changed = valid.clone();
        changed.content_length = Some(1);
        assert_eq!(validate_request(&session, &changed).unwrap_err().0, 400);
        let mut changed = valid.clone();
        changed.target = "//evil.example/api/branches".into();
        assert_eq!(validate_request(&session, &changed).unwrap_err().0, 400);
        let mut changed = valid;
        changed.target = "/api/branches#token".into();
        assert_eq!(validate_request(&session, &changed).unwrap_err().0, 400);

        let body = br#"{"review":"00000000000000000000000000000001","expected_head":"00000000000000000000000000000002","transaction":"00000000000000000000000000000003","text":"hello"}"#;
        let post = Request {
            method: "POST".into(),
            target: "/api/review-comment".into(),
            host: Some(session.host.clone()),
            origin: Some(format!("http://{}", session.host)),
            authorization: Some(format!("Bearer {}", hex::encode(session.token))),
            content_type: Some("application/json".into()),
            content_length: Some(body.len()),
            transfer_encoding: false,
            body: body.to_vec(),
        };
        assert!(validate_request(&session, &post).is_ok());
        let mut changed = post.clone();
        changed.origin = None;
        assert_eq!(validate_request(&session, &changed).unwrap_err().0, 400);
        let mut changed = post.clone();
        changed.content_type = Some("text/plain".into());
        assert_eq!(validate_request(&session, &changed).unwrap_err().0, 400);
        let mut changed = post.clone();
        changed.authorization = None;
        assert_eq!(validate_request(&session, &changed).unwrap_err().0, 403);
    }

    #[test]
    fn listener_accepts_only_loopback_peers() {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
        assert!(accept_peer(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            1234
        )));
        assert!(!accept_peer(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            1234
        )));
        assert!(accept_peer(SocketAddr::new(
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            1234
        )));
    }

    #[test]
    fn previews_exact_opaque_text_and_png_under_the_local_session() {
        use clap::Parser;

        #[derive(Parser)]
        struct OpaqueArgs {
            #[command(subcommand)]
            command: crate::opaque::OpaqueCommand,
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repo");
        let file = dir.path().join("README.md");
        drop(Repository::create(&path, ProjectId::from_bytes([6; 16])).unwrap());
        let save = |mark, bytes: &[u8], previous: Option<&str>| {
            std::fs::write(&file, bytes).unwrap();
            let transaction = TransactionId::from_bytes([mark; 16]).to_string();
            let mut args = vec![
                "opaque",
                "save",
                path.to_str().unwrap(),
                file.to_str().unwrap(),
                "--transaction",
                &transaction,
            ];
            if let Some(previous) = previous {
                args.extend(["--expected-head", previous]);
            }
            let parsed = OpaqueArgs::parse_from(args);
            crate::opaque::run(parsed.command).unwrap()["receipt"]["revision"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let first = b"# Casa\n<script>text only</script>\n";
        let initial = save(1, first, None);
        let second = save(2, b"# Casa\nSecond revision\n", Some(&initial));
        let large_file = vec![b'a'; (5 << 20) + 1];
        let oversized = save(3, &large_file, Some(&second));
        let png = hex::decode(concat!(
            "89504e470d0a1a0a0000000d494844520000000100000001",
            "08060000001f15c4890000000d49444154789c63606060f80f",
            "00010401005fe5c34b0000000049454e44ae426082"
        ))
        .unwrap();
        let image = save(4, &png, Some(&oversized));
        let mut too_wide = png.clone();
        too_wide[16..20].copy_from_slice(&8193_u32.to_be_bytes());
        let oversized_image = save(5, &too_wide, Some(&image));
        let csv = save(6, b"Item;Quantity\r\nWall;12,5\r\n", Some(&oversized_image));
        let tsv = save(
            7,
            b"Item, description\tQuantity\r\nWall; A\t12,5\r\n",
            Some(&csv),
        );
        let repo = Repository::open(&path).unwrap();
        let mut service = WebService {
            repo: Arc::new(repo),
            session: WebSession {
                host: "127.0.0.1:1234".into(),
                token: [8; 32],
            },
            presentation: ProjectPresentation::default(),
            scene_files: LocalScenes::default(),
            history_index: None,
            merge_base_cache: Default::default(),
            scene_provider: None,
            allow_review_writes: true,
        };
        let mut req = read_request(&mut Cursor::new(format!(
            "GET /api/file-text?revision={initial} HTTP/1.1\r\nHost: 127.0.0.1:1234\r\n\r\n"
        )))
        .ok()
        .unwrap();
        assert_eq!(service.respond(&req).status, 403);
        req.authorization = Some(format!("Bearer {}", hex::encode([8; 32])));
        let response = service.respond(&req);
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type, "text/plain; charset=utf-8");
        assert_eq!(response.body, first);
        req.target = format!("/api/file-markdown?revision={initial}");
        let markdown = service.respond(&req);
        assert_eq!(markdown.status, 200);
        let nodes: serde_json::Value = serde_json::from_slice(&markdown.body).unwrap();
        assert_eq!(nodes[0], serde_json::json!({"op":"open","tag":"h1"}));
        assert!(nodes.as_array().unwrap().iter().any(|node| {
            node["op"] == "text" && node["text"].as_str().unwrap_or("").contains("<script>")
        }));
        assert!(
            !nodes
                .as_array()
                .unwrap()
                .iter()
                .any(|node| node["tag"] == "script")
        );
        req.target = format!("/api/file-text?revision={second}");
        assert_eq!(service.respond(&req).body, b"# Casa\nSecond revision\n");
        req.target = format!("/api/file-diff?before={initial}&after={second}");
        let diff = service.respond(&req);
        assert_eq!(diff.status, 200);
        let diff: serde_json::Value = serde_json::from_slice(&diff.body).unwrap();
        assert_eq!(diff["added"], 1);
        assert_eq!(diff["removed"], 1);
        assert_eq!(diff["lines"][1]["text"], "<script>text only</script>\n");
        assert_eq!(diff["lines"][2]["text"], "Second revision\n");
        req.target = format!("/api/file-diff?before={initial}&after={second}&path=README.md");
        assert_eq!(service.respond(&req).status, 400);
        req.target = format!("/api/file-text?revision={oversized}");
        assert_eq!(service.respond(&req).status, 413);
        req.target = format!("/api/file-text?revision={second}&path=README.md");
        assert_eq!(service.respond(&req).status, 400);
        req.target = format!("/api/revision?revision={image}");
        let details = service.respond(&req);
        let details: serde_json::Value = serde_json::from_slice(&details.body).unwrap();
        assert_eq!(details["opaque_file"], true);
        req.target = format!("/api/file-download?revision={oversized}");
        let downloaded = service.respond(&req);
        assert_eq!(downloaded.status, 200);
        assert_eq!(downloaded.content_type, "application/octet-stream");
        assert!(
            downloaded
                .extra_headers
                .contains(&("Content-Disposition", "attachment".into()))
        );
        assert!(downloaded.body.is_empty());
        let mut wire = Vec::new();
        write_response(&mut wire, downloaded).unwrap();
        let boundary = wire
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .unwrap();
        let headers = std::str::from_utf8(&wire[..boundary]).unwrap();
        assert!(headers.contains(&format!("Content-Length: {}", large_file.len())));
        assert_eq!(&wire[boundary + 4..], large_file);
        req.target = format!("/api/file-png?revision={image}");
        let rendered = service.respond(&req);
        assert_eq!(rendered.status, 200);
        assert_eq!(rendered.content_type, "image/png");
        assert_eq!(rendered.body, png);
        req.target = format!("/api/file-png?revision={oversized_image}");
        assert_eq!(service.respond(&req).status, 413);
        req.target = format!("/api/file-png?revision={initial}");
        assert_eq!(service.respond(&req).status, 400);
        req.target = format!("/api/file-csv?revision={csv}");
        let table = service.respond(&req);
        assert_eq!(table.status, 200);
        let table: serde_json::Value = serde_json::from_slice(&table.body).unwrap();
        assert_eq!(table["headings"], serde_json::json!(["Item", "Quantity"]));
        assert_eq!(table["rows"], serde_json::json!([["Wall", "12,5"]]));
        req.target = format!("/api/file-tsv?revision={tsv}");
        let table = service.respond(&req);
        assert_eq!(table.status, 200);
        let table: serde_json::Value = serde_json::from_slice(&table.body).unwrap();
        assert_eq!(
            table["headings"],
            serde_json::json!(["Item, description", "Quantity"])
        );
        assert_eq!(table["rows"], serde_json::json!([["Wall; A", "12,5"]]));
        req.authorization = None;
        req.target = format!("/api/file-png?revision={image}");
        assert_eq!(service.respond(&req).status, 403);
    }

    #[test]
    fn journal_profile_reads_reviews_without_advertising_local_review_writes() {
        let directory = tempfile::tempdir().unwrap();
        let repo = Repository::create(
            directory.path().join("project"),
            ProjectId::from_bytes([110; 16]),
        )
        .unwrap();
        let host = "127.0.0.1:1234";
        let token = [8; 32];
        let mut service = WebService {
            repo: Arc::new(repo),
            session: WebSession {
                host: host.into(),
                token,
            },
            presentation: ProjectPresentation::default(),
            scene_files: LocalScenes::default(),
            history_index: None,
            merge_base_cache: Default::default(),
            scene_provider: None,
            allow_review_writes: true,
        };
        let project = |service: &WebService| -> serde_json::Value {
            serde_json::from_slice(&service.project().unwrap()).unwrap()
        };
        assert_eq!(project(&service)["open_reviews"], true);
        service.repo.enable_authority_journal().unwrap();
        assert_eq!(project(&service)["open_reviews"], false);
        assert_eq!(project(&service)["write_comments"], false);
        let request = Request {
            method: "POST".into(),
            target: "/api/review-open".into(),
            host: Some(host.into()),
            origin: Some(format!("http://{host}")),
            authorization: Some(format!("Bearer {}", hex::encode(token))),
            content_type: Some("application/json".into()),
            content_length: Some(2),
            transfer_encoding: false,
            body: b"{}".to_vec(),
        };
        assert_eq!(service.respond(&request).status, 405);
        let read = Request {
            method: "GET".into(),
            target: "/api/reviews".into(),
            content_type: None,
            content_length: None,
            body: Vec::new(),
            ..request
        };
        assert_eq!(service.respond(&read).status, 200);
    }

    #[test]
    fn service_serves_embedded_page_and_only_authorized_local_data() {
        let directory = tempfile::tempdir().unwrap();
        let repo = Repository::create(
            directory.path().join("project"),
            ProjectId::from_bytes([31; 16]),
        )
        .unwrap();
        let session = WebSession {
            host: "127.0.0.1:1234".into(),
            token: [8; 32],
        };
        let mut service = WebService {
            repo: Arc::new(repo),
            session,
            presentation: ProjectPresentation::default(),
            scene_files: LocalScenes::default(),
            history_index: None,
            merge_base_cache: Default::default(),
            scene_provider: None,
            allow_review_writes: true,
        };
        let host = service.session.host.clone();
        let token = service.session.token;

        let page = service.respond(&Request {
            method: "GET".into(),
            target: "/".into(),
            host: Some(host.clone()),
            origin: None,
            authorization: None,
            content_type: None,
            content_length: None,
            transfer_encoding: false,
            body: Vec::new(),
        });
        assert_eq!(page.status, 200);
        let page = String::from_utf8(page.body).unwrap();
        assert!(page.contains("id=\"contents-branch-select\""));
        assert!(page.contains("id=\"project-model-name\""));
        assert!(page.contains("id=\"contents-history\""));
        assert!(page.contains("id=\"model-panel\""));
        assert!(page.contains("/scene_diff.js"));
        assert!(page.contains("/model_viewer.js"));
        assert!(page.contains("id=\"model-canvas\""));

        let request = Request {
            method: "GET".into(),
            target: "/api/branches".into(),
            host: Some(host),
            origin: None,
            authorization: Some(format!("Bearer {}", hex::encode(token))),
            content_type: None,
            content_length: None,
            transfer_encoding: false,
            body: Vec::new(),
        };
        let response = service.respond(&request);
        assert_eq!(response.status, 200);
        let branches: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(branches["branches"][0]["name"], "main");

        let app_request = Request {
            target: "/app.js".into(),
            ..request.clone()
        };
        let app = service.respond(&app_request);
        assert_eq!(app.status, 200);
        let app = String::from_utf8(app.body).unwrap();
        assert!(app.contains("appendComparisonOverview"));
        assert!(app.contains("Show technical revision details"));

        let diff_request = Request {
            target: "/scene_diff.js".into(),
            ..request.clone()
        };
        let diff = service.respond(&diff_request);
        assert_eq!(diff.status, 200);
        assert!(String::from_utf8(diff.body).unwrap().contains("createDiff"));

        let viewer_request = Request {
            target: "/model_viewer.js".into(),
            ..request.clone()
        };
        let viewer = service.respond(&viewer_request);
        assert_eq!(viewer.status, 200);
        let viewer = String::from_utf8(viewer.body).unwrap();
        assert!(viewer.contains("parseScene"));
        assert!(viewer.contains("drawElements"));

        let style_request = Request {
            target: "/style.css".into(),
            ..request.clone()
        };
        let style = service.respond(&style_request);
        assert_eq!(style.status, 200);
        assert!(
            String::from_utf8(style.body)
                .unwrap()
                .contains(".model-viewport")
        );

        let scene_request = Request {
            target: format!("/api/scene?revision={}", ContentId::hash(b"missing scene")),
            ..request.clone()
        };
        let scene = service.respond(&scene_request);
        assert_eq!(scene.status, 503);
        assert!(
            String::from_utf8(scene.body)
                .unwrap()
                .contains("No format adapter")
        );

        let project_request = Request {
            target: "/api/project".into(),
            ..request.clone()
        };
        let response = service.respond(&project_request);
        assert_eq!(response.status, 200);
        let project: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(
            project["project"],
            ProjectId::from_bytes([31; 16]).to_string()
        );

        let mut unauthorized = request;
        unauthorized.authorization = None;
        assert_eq!(service.respond(&unauthorized).status, 403);
    }

    #[test]
    fn comparison_endpoint_returns_bounded_raw_record_changes_without_mutation() {
        use bimv_core::{Change, CommitRequest, ElementId};

        let directory = tempfile::tempdir().unwrap();
        let project = ProjectId::from_bytes([81; 16]);
        let repository_path = directory.path().join("project");
        let repo = Repository::create(&repository_path, project).unwrap();
        let element = ElementId::from_bytes([82; 16]);
        let removed_element = ElementId::from_bytes([83; 16]);
        let added_element = ElementId::from_bytes([84; 16]);
        let base = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([83; 16]),
                expected_head: None,
                changes: vec![
                    Change {
                        element,
                        expected: None,
                        value: Some(b"before".to_vec()),
                    },
                    Change {
                        element: removed_element,
                        expected: None,
                        value: Some(b"removed".to_vec()),
                    },
                ],
                message: "Base".into(),
            })
            .unwrap()
            .revision;
        repo.create_branch("feature", Some(base)).unwrap();
        let changed = repo
            .commit(&CommitRequest {
                branch: "feature".into(),
                transaction: TransactionId::from_bytes([84; 16]),
                expected_head: Some(base),
                changes: vec![
                    Change {
                        element,
                        expected: Some(Repository::blob_id(b"before")),
                        value: Some(b"after".to_vec()),
                    },
                    Change {
                        element: removed_element,
                        expected: Some(Repository::blob_id(b"removed")),
                        value: None,
                    },
                    Change {
                        element: added_element,
                        expected: None,
                        value: Some(b"added".to_vec()),
                    },
                ],
                message: "Changed record".into(),
            })
            .unwrap()
            .revision;
        let before_main = repo.head("main").unwrap();
        let before_feature = repo.head("feature").unwrap();
        let witness = repository_path.join(".bimv-storage/witness.json");
        let before_witness = std::fs::read(&witness).unwrap();
        let mut service = WebService {
            repo: Arc::new(repo),
            session: WebSession {
                host: "127.0.0.1:1234".into(),
                token: [85; 32],
            },
            presentation: ProjectPresentation::default(),
            scene_files: LocalScenes::default(),
            history_index: None,
            merge_base_cache: Default::default(),
            scene_provider: None,
            allow_review_writes: true,
        };
        let target = format!("/api/compare?before={base}&after={changed}");
        let request = Request {
            method: "GET".into(),
            target,
            host: Some(service.session.host.clone()),
            origin: None,
            authorization: Some(format!("Bearer {}", hex::encode(service.session.token))),
            content_type: None,
            content_length: None,
            transfer_encoding: false,
            body: Vec::new(),
        };
        let response = service.respond(&request);
        assert_eq!(response.status, 200);
        let report: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(report["report"]["changes"], 3);
        assert_eq!(report["report"]["modified"], 1);
        assert_eq!(report["report"]["removed"], 1);
        assert_eq!(report["report"]["added"], 1);
        assert_eq!(report["changes"][0]["element"], element.to_string());
        assert_eq!(
            report["changes"][0]["before"],
            Repository::blob_id(b"before").to_string()
        );
        assert_eq!(
            report["changes"][0]["after"],
            Repository::blob_id(b"after").to_string()
        );
        assert_eq!(report["changes"][1]["element"], removed_element.to_string());
        assert_eq!(
            report["changes"][1]["before"],
            Repository::blob_id(b"removed").to_string()
        );
        assert!(report["changes"][1]["after"].is_null());
        assert_eq!(report["changes"][2]["element"], added_element.to_string());
        assert!(report["changes"][2]["before"].is_null());
        assert_eq!(
            report["changes"][2]["after"],
            Repository::blob_id(b"added").to_string()
        );

        let malformed = Request {
            target: format!("/api/compare?before={base}&after={changed}&after={changed}"),
            ..request
        };
        assert_eq!(service.respond(&malformed).status, 400);
        let history = Request {
            target: format!("/api/history-distance?before={base}&after={changed}"),
            ..malformed
        };
        let response = service.respond(&history);
        assert_eq!(response.status, 200);
        let report: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(report["before"], base.to_string());
        assert_eq!(report["after"], changed.to_string());
        assert_eq!(
            report["distance"],
            serde_json::json!({"left_only":0,"right_only":1,"shared":1})
        );
        assert_eq!(service.repo.head("main").unwrap(), before_main);
        assert_eq!(service.repo.head("feature").unwrap(), before_feature);
        assert_eq!(std::fs::read(witness).unwrap(), before_witness);
    }

    #[test]
    fn local_review_web_preserves_discussion_when_replacing_a_proposal() {
        use bimv_core::{Change, CommitRequest, ElementId, review::Anchor, review::Proposal};

        let directory = tempfile::tempdir().unwrap();
        let repo = Repository::create(
            directory.path().join("project"),
            ProjectId::from_bytes([61; 16]),
        )
        .unwrap();
        let element = ElementId::from_bytes([62; 16]);
        let base = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([63; 16]),
                expected_head: None,
                changes: vec![Change {
                    element,
                    expected: None,
                    value: Some(b"model".to_vec()),
                }],
                message: "Initial model".into(),
            })
            .unwrap()
            .revision;
        repo.create_branch("topic", Some(base)).unwrap();
        let review = TransactionId::from_bytes([64; 16]);
        let opened = repo
            .open_local_review(
                review,
                Proposal {
                    source_branch: "topic".into(),
                    source: base,
                    destination_branch: "main".into(),
                    destination: base,
                    base,
                    candidate: None,
                    title: "Review a model change".into(),
                },
                GraphLimits::default(),
            )
            .unwrap();
        repo.comment_local_review(
            review,
            opened.revision,
            TransactionId::from_bytes([65; 16]),
            Anchor::Project,
            "Please check the room layout.".into(),
        )
        .unwrap();
        let head_before = repo.head(&format!("review/{review}")).unwrap();
        let mut service = WebService {
            repo: Arc::new(repo),
            session: WebSession {
                host: "127.0.0.1:1234".into(),
                token: [66; 32],
            },
            presentation: ProjectPresentation::default(),
            scene_files: LocalScenes::default(),
            history_index: None,
            merge_base_cache: Default::default(),
            scene_provider: None,
            allow_review_writes: true,
        };

        let first = service
            .review_history(&format!("/api/review-history?review={review}&limit=1"))
            .unwrap();
        let first: serde_json::Value = serde_json::from_slice(&first).unwrap();
        assert_eq!(first["events"].as_array().unwrap().len(), 1);
        assert_eq!(first["events"][0]["event"]["kind"], "comment");
        assert_eq!(
            first["events"][0]["event"]["data"]["text"],
            "Please check the room layout."
        );
        let cursor = first["next"].as_str().unwrap();
        let older = service
            .review_history(&format!(
                "/api/review-history?review={review}&start={cursor}&limit=1"
            ))
            .unwrap();
        let older: serde_json::Value = serde_json::from_slice(&older).unwrap();
        assert_eq!(older["events"][0]["event"]["kind"], "open");
        assert!(older["next"].is_null());
        assert_eq!(
            service.repo.head(&format!("review/{review}")).unwrap(),
            head_before
        );

        let transaction = TransactionId::from_bytes([67; 16]);
        let body = serde_json::to_vec(&serde_json::json!({
            "review": review,
            "expected_head": head_before,
            "transaction": transaction,
            "anchor": {"kind": "project"},
            "text": "Added from the local browser."
        }))
        .unwrap();
        let request = Request {
            method: "POST".into(),
            target: "/api/review-comment".into(),
            host: Some(service.session.host.clone()),
            origin: Some(format!("http://{}", service.session.host)),
            authorization: Some(format!("Bearer {}", hex::encode(service.session.token))),
            content_type: Some("application/json".into()),
            content_length: Some(body.len()),
            transfer_encoding: false,
            body,
        };
        assert_eq!(service.respond(&request).status, 200);
        let committed_head = service.repo.head(&format!("review/{review}")).unwrap();
        assert_ne!(committed_head, head_before);
        assert_eq!(service.respond(&request).status, 200);
        assert_eq!(
            service.repo.head(&format!("review/{review}")).unwrap(),
            committed_head
        );
        let updated: serde_json::Value = serde_json::from_slice(
            &service
                .review_history(&format!("/api/review-history?review={review}&limit=10"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(updated["events"].as_array().unwrap().len(), 3);
        assert_eq!(
            updated["events"][0]["event"]["data"]["text"],
            "Added from the local browser."
        );

        let mut cross_origin = request;
        cross_origin.origin = Some("http://localhost:1234".into());
        assert_eq!(service.respond(&cross_origin).status, 403);
        assert_eq!(
            service.repo.head(&format!("review/{review}")).unwrap(),
            committed_head
        );

        let source = service
            .repo
            .commit(&CommitRequest {
                branch: "topic".into(),
                transaction: TransactionId::from_bytes([68; 16]),
                expected_head: Some(base),
                changes: vec![Change {
                    element: ElementId::from_bytes([69; 16]),
                    expected: None,
                    value: Some(b"addition".to_vec()),
                }],
                message: "Advance proposed model".into(),
            })
            .unwrap()
            .revision;
        let mut query = Request {
            method: "GET".into(),
            target: format!("/api/merge-bases?left={source}&right={base}"),
            host: cross_origin.host.clone(),
            origin: cross_origin.origin.clone(),
            authorization: cross_origin.authorization.clone(),
            content_type: None,
            content_length: None,
            transfer_encoding: false,
            body: Vec::new(),
        };
        assert_eq!(service.respond(&query).status, 403);
        query.origin = None;
        let response = service.respond(&query);
        assert_eq!(response.status, 200);
        let merge_bases: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(merge_bases["bases"], serde_json::json!([base]));
        assert!(merge_bases["next_after"].is_null());
        let replacement = TransactionId::from_bytes([70; 16]);
        let mut payload = serde_json::json!({
            "review": review,
            "expected_head": head_before,
            "replacement": replacement,
            "reason": "The source branch advanced.",
            "proposal": {
                "transaction": TransactionId::from_bytes([71; 16]),
                "source_branch": "topic",
                "source": source,
                "destination_branch": "main",
                "destination": base,
                "title": "Review a model change"
            }
        });
        let mut replace = cross_origin;
        replace.target = "/api/review-replace".into();
        replace.origin = Some(format!("http://{}", service.session.host));
        replace.body = serde_json::to_vec(&payload).unwrap();
        replace.content_length = Some(replace.body.len());
        assert_eq!(service.respond(&replace).status, 409);
        assert!(
            service
                .repo
                .local_review_history(replacement, None, 10)
                .is_err()
        );
        payload["expected_head"] = serde_json::to_value(committed_head).unwrap();
        replace.body = serde_json::to_vec(&payload).unwrap();
        replace.content_length = Some(replace.body.len());
        assert_eq!(service.respond(&replace).status, 200);
        assert_eq!(service.respond(&replace).status, 200);
        let history = |id| {
            serde_json::from_slice::<serde_json::Value>(
                &service
                    .review_history(&format!("/api/review-history?review={id}&limit=10"))
                    .unwrap(),
            )
            .unwrap()
        };
        let original = history(review);
        assert_eq!(original["status"], "superseded");
        assert_eq!(original["events"].as_array().unwrap().len(), 4);
        assert_eq!(
            original["events"][0]["event"]["data"]["replacement"]["review"],
            replacement.to_string()
        );
        assert_eq!(original["events"][1]["event"]["kind"], "comment");
        let updated = history(replacement);
        assert_eq!(updated["status"], "open");
        assert_eq!(updated["events"].as_array().unwrap().len(), 1);
        assert_eq!(
            updated["events"][0]["event"]["data"]["previous"]["review"],
            review.to_string()
        );
        assert_eq!(updated["proposal"]["base"], base.to_string());
        assert_eq!(updated["proposal"]["source"], source.to_string());
        assert_eq!(service.repo.head("topic").unwrap(), Some(source));
        assert_eq!(service.repo.head("main").unwrap(), Some(base));
    }

    #[test]
    fn reviews_endpoint_returns_contiguous_pages_by_review_id() {
        use bimv_core::{Change, CommitRequest, ElementId, review::Proposal};

        let directory = tempfile::tempdir().unwrap();
        let repo = Repository::create(
            directory.path().join("project"),
            ProjectId::from_bytes([81; 16]),
        )
        .unwrap();
        let base = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([82; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([83; 16]),
                    expected: None,
                    value: Some(b"model".to_vec()),
                }],
                message: "Initial model".into(),
            })
            .unwrap()
            .revision;
        repo.create_branch("topic", Some(base)).unwrap();
        let ids = [
            TransactionId::from_bytes([84; 16]),
            TransactionId::from_bytes([85; 16]),
        ];
        for (index, review) in ids.into_iter().enumerate() {
            repo.open_local_review(
                review,
                Proposal {
                    source_branch: "topic".into(),
                    source: base,
                    destination_branch: "main".into(),
                    destination: base,
                    base,
                    candidate: None,
                    title: format!("Review {index}"),
                },
                GraphLimits::default(),
            )
            .unwrap();
        }
        let service = WebService {
            repo: Arc::new(repo),
            session: WebSession {
                host: "127.0.0.1:1234".into(),
                token: [86; 32],
            },
            presentation: ProjectPresentation::default(),
            scene_files: LocalScenes::default(),
            history_index: None,
            merge_base_cache: Default::default(),
            scene_provider: None,
            allow_review_writes: true,
        };

        let first = service.reviews("/api/reviews?limit=1").unwrap();
        let first: serde_json::Value = serde_json::from_slice(&first).unwrap();
        assert_eq!(first["reviews"].as_array().unwrap().len(), 1);
        assert_eq!(first["reviews"][0]["review"], ids[0].to_string());
        let cursor = first["next_after"].as_str().unwrap();
        let second = service
            .reviews(&format!("/api/reviews?after={cursor}&limit=1"))
            .unwrap();
        let second: serde_json::Value = serde_json::from_slice(&second).unwrap();
        assert_eq!(second["reviews"].as_array().unwrap().len(), 1);
        assert_eq!(second["reviews"][0]["review"], ids[1].to_string());
        assert!(second["next_after"].is_null());
    }

    #[test]
    fn branches_endpoint_returns_contiguous_name_ordered_pages() {
        let directory = tempfile::tempdir().unwrap();
        let repo = Repository::create(
            directory.path().join("project"),
            ProjectId::from_bytes([91; 16]),
        )
        .unwrap();
        repo.create_branch("alpha", None).unwrap();
        repo.create_branch("beta/phase", None).unwrap();
        let service = WebService {
            repo: Arc::new(repo),
            session: WebSession {
                host: "127.0.0.1:1234".into(),
                token: [92; 32],
            },
            presentation: ProjectPresentation::default(),
            scene_files: LocalScenes::default(),
            history_index: None,
            merge_base_cache: Default::default(),
            scene_provider: None,
            allow_review_writes: true,
        };

        let page = |target: &str| {
            let response = service.branches(target);
            assert_eq!(response.status, 200);
            serde_json::from_slice::<serde_json::Value>(&response.body).unwrap()
        };
        let first = page("/api/branches?limit=1");
        assert_eq!(first["branches"][0]["name"], "alpha");
        let selected = service.branch("/api/branch?name=beta%2Fphase");
        assert_eq!(selected.status, 200);
        let selected: serde_json::Value = serde_json::from_slice(&selected.body).unwrap();
        assert_eq!(
            selected,
            serde_json::json!({"name":"beta/phase","head":null})
        );
        assert_eq!(service.branch("/api/branch?name=missing").status, 404);
        assert_eq!(
            service.branch("/api/branch?name=main&name=alpha").status,
            400
        );

        let cursor = first["next_after"].as_str().unwrap();
        let second = page(&format!(
            "/api/branches?after={}&limit=1",
            cursor.replace('/', "%2F")
        ));
        assert_eq!(second["branches"][0]["name"], "beta/phase");
        let cursor = second["next_after"].as_str().unwrap();
        let third = page(&format!("/api/branches?after={cursor}&limit=1"));
        assert_eq!(third["branches"][0]["name"], "main");
        assert!(third["next_after"].is_null());
    }

    #[test]
    fn history_pages_reuse_one_bounded_index_until_the_branch_tip_changes() {
        use bimv_core::{Change, CommitRequest, ElementId, TransactionId};

        let directory = tempfile::tempdir().unwrap();
        let repo = Repository::create(
            directory.path().join("project"),
            ProjectId::from_bytes([41; 16]),
        )
        .unwrap();
        let element = ElementId::from_bytes([42; 16]);
        let first = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([43; 16]),
                expected_head: None,
                changes: vec![Change {
                    element,
                    expected: None,
                    value: Some(b"first".to_vec()),
                }],
                message: "First local revision".into(),
            })
            .unwrap();
        let session = WebSession {
            host: "127.0.0.1:1234".into(),
            token: [9; 32],
        };
        let mut service = WebService {
            repo: Arc::new(repo),
            session,
            presentation: ProjectPresentation::default(),
            scene_files: LocalScenes::default(),
            history_index: None,
            merge_base_cache: Default::default(),
            scene_provider: None,
            allow_review_writes: true,
        };

        let metadata = service
            .revision(&format!("/api/revision?revision={}", first.revision))
            .unwrap();
        let metadata: serde_json::Value = serde_json::from_slice(&metadata).unwrap();
        assert_eq!(metadata["revision"], first.revision.to_string());
        assert_eq!(metadata["parents"], serde_json::json!([]));
        assert!(service.history_index.is_none());

        let page = service
            .history("/api/history?branch=main&offset=0&limit=1")
            .unwrap();
        let page: serde_json::Value = serde_json::from_slice(&page).unwrap();
        assert_eq!(page["total_revisions"], 1);
        let cached = service.history_index.as_ref().unwrap().graph.clone();

        service
            .history("/api/history?branch=main&offset=1&limit=1")
            .unwrap();
        assert!(Arc::ptr_eq(
            &cached,
            &service.history_index.as_ref().unwrap().graph
        ));

        service
            .repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([44; 16]),
                expected_head: Some(first.revision),
                changes: vec![Change {
                    element,
                    expected: Some(Repository::blob_id(b"first")),
                    value: Some(b"second".to_vec()),
                }],
                message: "Second local revision".into(),
            })
            .unwrap();
        let updated = service
            .history("/api/history?branch=main&offset=0&limit=2")
            .unwrap();
        let updated: serde_json::Value = serde_json::from_slice(&updated).unwrap();
        assert_eq!(updated["total_revisions"], 2);
        assert!(!Arc::ptr_eq(
            &cached,
            &service.history_index.as_ref().unwrap().graph
        ));
    }
}
