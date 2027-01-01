// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! OpenSSH adapter for the bounded transfer stream. No repository authority
//! or project authorship is inferred from SSH authentication.

use super::{Result, initialize_cache, manifest_file, remaining};
use bimv_core::{ContentId, DeltaBaseOffer, Error, ProjectId};
use bimv_exchange::{
    ExchangeLimits,
    transfer::{Limits, Sender, stream},
};
use std::{
    io::{self, BufReader, BufWriter, Read, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

pub(super) fn serve(
    artifact: &Path,
    manifest: &Path,
    limits: Limits,
    started: Instant,
) -> Result<()> {
    with_server(limits, started, |input, output| {
        let (manifest, _) = manifest_file(manifest, limits, started)?;
        let sender = Sender::open(artifact, manifest, remaining(limits, started)?)?;
        Ok(stream::serve(
            input,
            output,
            sender,
            remaining(limits, started)?,
        )?)
    })
}

pub(super) fn serve_replica(
    backup: &Path,
    manifest: &Path,
    limits: Limits,
    started: Instant,
) -> Result<()> {
    with_server(limits, started, |input, output| {
        let (manifest, _) = manifest_file(manifest, limits, started)?;
        let sender = Sender::open(backup, manifest, remaining(limits, started)?)?;
        Ok(stream::serve_replica(
            input,
            output,
            sender,
            remaining(limits, started)?,
        )?)
    })
}

pub(super) fn serve_delta(
    source: stream::DeltaSource<'_>,
    limits: Limits,
    exchange: ExchangeLimits,
    started: Instant,
) -> Result<()> {
    with_server(limits, started, |input, output| {
        Ok(stream::serve_delta(
            input,
            output,
            source,
            remaining(limits, started)?,
            exchange,
        )?)
    })
}

pub(super) fn with_server(
    limits: Limits,
    started: Instant,
    operation: impl FnOnce(BufReader<io::StdinLock<'_>>, BufWriter<io::StdoutLock<'_>>) -> Result<()>,
) -> Result<()> {
    // Stdio can block even while the SSH connection itself stays alive.
    // This is a dedicated read-only command, so expiry can exit the process.
    let timeout = remaining(limits, started)?.max_duration;
    let (complete, waiting) = mpsc::channel::<()>();
    thread::scope(|scope| {
        scope.spawn(move || {
            if waiting.recv_timeout(timeout) == Err(RecvTimeoutError::Timeout) {
                std::process::exit(124);
            }
        });
        let result = operation(
            BufReader::with_capacity(64 * 1024, io::stdin().lock()),
            BufWriter::with_capacity(64 * 1024, io::stdout().lock()),
        );
        let _ = complete.send(());
        result
    })
}

fn valid_ssh_name(name: &str) -> bool {
    name.len() <= 128
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(super) struct Endpoint<'a> {
    pub host: &'a str,
    pub subsystem: &'a str,
    pub config: Option<&'a Path>,
}

pub(super) fn fetch(
    endpoint: Endpoint<'_>,
    cache: &Path,
    expected_manifest: ContentId,
    max_chunks: usize,
    limits: Limits,
    started: Instant,
) -> Result<stream::DownloadReport> {
    with_ssh(endpoint, limits, started, |input, output| {
        let download = stream::Download::connect(
            input,
            output,
            expected_manifest,
            remaining(limits, started)?,
        )?;
        initialize_cache(cache)?;
        Ok(download.receive(cache, max_chunks)?)
    })
}

const SCENE_REQUEST: &[u8; 8] = b"GBSCGET1";

pub(super) fn serve_scenes(
    root: &Path,
    project: ProjectId,
    limits: Limits,
    started: Instant,
) -> Result<()> {
    if crate::scenes::check_directory(root)?.is_none() {
        return Err("published scene directory is missing".into());
    }
    with_server(limits, started, |mut input, mut output| {
        let mut request = [0; 56];
        input.read_exact(&mut request)?;
        if &request[..8] != SCENE_REQUEST || &request[8..24] != project.as_bytes() {
            return Err("scene request has an unexpected protocol or project".into());
        }
        let revision = ContentId::from_bytes(request[24..].try_into()?);
        let package = root.join(revision.to_string());
        if crate::scenes::check_directory(&package)?.is_none() {
            output.write_all(&[0])?;
            output.flush()?;
            return Ok(());
        }
        let manifest_path = package.join("manifest.bin");
        match std::fs::symlink_metadata(&manifest_path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                output.write_all(&[0])?;
                output.flush()?;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        let (manifest, id) = manifest_file(&manifest_path, limits, started)?;
        if !manifest.is_scene_set() || manifest.project != project {
            return Err("published scene transfer has an unexpected kind or project".into());
        }
        let index = manifest.checksum;
        let sender = Sender::open(
            &package.join("scene-set.bin"),
            manifest,
            remaining(limits, started)?,
        )?;
        output.write_all(&[1])?;
        output.write_all(id.as_bytes())?;
        output.write_all(index.as_bytes())?;
        output.flush()?;
        Ok(stream::serve(
            input,
            output,
            sender,
            remaining(limits, started)?,
        )?)
    })
}

pub(super) fn fetch_scenes(
    endpoint: Endpoint<'_>,
    cache: &Path,
    selection: (ProjectId, ContentId),
    max_chunks: usize,
    limits: Limits,
    started: Instant,
) -> Result<Option<(stream::DownloadReport, ContentId)>> {
    with_ssh(endpoint, limits, started, |mut input, mut output| {
        output.write_all(SCENE_REQUEST)?;
        output.write_all(selection.0.as_bytes())?;
        output.write_all(selection.1.as_bytes())?;
        output.flush()?;
        let mut status = [0];
        input.read_exact(&mut status)?;
        match status {
            [0] => return Ok(None),
            [1] => {}
            _ => return Err("unknown scene advertisement status".into()),
        }
        let mut id = [0; 32];
        let mut index = [0; 32];
        input.read_exact(&mut id)?;
        input.read_exact(&mut index)?;
        let index = ContentId::from_bytes(index);
        let download = stream::Download::connect(
            input,
            output,
            ContentId::from_bytes(id),
            remaining(limits, started)?,
        )?;
        if !download.manifest().is_scene_set()
            || download.manifest().project != selection.0
            || download.manifest().checksum != index
        {
            return Err(
                "advertised scene manifest differs from the requested project or index".into(),
            );
        }
        initialize_cache(cache)?;
        Ok(Some((download.receive(cache, max_chunks)?, index)))
    })
}

pub(super) fn fetch_replica(
    endpoint: Endpoint<'_>,
    cache: &Path,
    request: stream::ReplicaRequest,
    max_chunks: usize,
    limits: Limits,
    started: Instant,
) -> Result<stream::DownloadReport> {
    with_ssh(endpoint, limits, started, |input, output| {
        let download =
            stream::Download::connect_replica(input, output, request, remaining(limits, started)?)?;
        initialize_cache(cache)?;
        Ok(download.receive(cache, max_chunks)?)
    })
}

pub(super) fn fetch_delta(
    link: DeltaLink<'_>,
    cache: &Path,
    request: &stream::DeltaRequest,
    max_chunks: usize,
    limits: Limits,
    started: Instant,
    retained: impl FnOnce(ContentId),
) -> Result<stream::DeltaDownloadReport> {
    let DeltaLink { endpoint, reuse } = link;
    if reuse.rounds > 1 {
        return reuse.round(endpoint, limits, started, |session| {
            let download = session.fetch(request, remaining(limits, started)?)?;
            receive_delta(download, cache, max_chunks, retained)
        });
    }
    with_ssh(endpoint, limits, started, |input, output| {
        let download =
            stream::DeltaDownload::connect(input, output, request, remaining(limits, started)?)?;
        receive_delta(download, cache, max_chunks, retained)
    })
}

fn receive_delta<R: Read, W: Write>(
    download: stream::DeltaDownload<R, W>,
    cache: &Path,
    max_chunks: usize,
    retained: impl FnOnce(ContentId),
) -> Result<stream::DeltaDownloadReport> {
    initialize_cache(cache)?;
    Ok(download.receive_checkpointed(cache, max_chunks, retained)?)
}

pub(super) struct SyncRequest<'a> {
    pub cache: &'a Path,
    pub project: ProjectId,
    pub dag: bool,
    pub offer_limit: usize,
    pub max_chunks: usize,
}

pub(super) enum SyncResult {
    AlreadyRetained(ContentId),
    Downloaded(stream::DeltaDownloadReport),
}

pub(super) fn sync_delta(
    link: DeltaLink<'_>,
    request: SyncRequest<'_>,
    limits: Limits,
    started: Instant,
    choose_offer: impl FnOnce(&DeltaBaseOffer) -> Result<Option<DeltaBaseOffer>>,
    retained: impl FnOnce(ContentId),
) -> Result<SyncResult> {
    let DeltaLink { endpoint, reuse } = link;
    if reuse.rounds > 1 {
        return reuse.round(endpoint, limits, started, |session| {
            let sync = session.sync(
                request.project,
                request.dag,
                request.offer_limit,
                remaining(limits, started)?,
            )?;
            sync_round(sync, request, choose_offer, retained)
        });
    }
    with_ssh(endpoint, limits, started, |input, output| {
        let sync = stream::DeltaSync::connect(
            input,
            output,
            request.project,
            request.dag,
            request.offer_limit,
            remaining(limits, started)?,
        )?;
        sync_round(sync, request, choose_offer, retained)
    })
}

fn sync_round<R: Read, W: Write>(
    sync: stream::DeltaSync<R, W>,
    request: SyncRequest<'_>,
    choose_offer: impl FnOnce(&DeltaBaseOffer) -> Result<Option<DeltaBaseOffer>>,
    retained: impl FnOnce(ContentId),
) -> Result<SyncResult> {
    let Some(offer) = choose_offer(sync.offer())? else {
        let head = sync.offer().candidates[0];
        sync.finish()?;
        return Ok(SyncResult::AlreadyRetained(head));
    };
    Ok(SyncResult::Downloaded(receive_delta(
        sync.download(offer)?,
        request.cache,
        request.max_chunks,
        retained,
    )?))
}

#[derive(Debug)]
struct Interrupted(String);

impl std::fmt::Display for Interrupted {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(output)
    }
}

impl std::error::Error for Interrupted {}

fn ssh_pipe_error(action: &str, error: io::Error) -> io::Error {
    let kind = error.kind();
    let message = if kind == io::ErrorKind::UnexpectedEof {
        format!("SSH subsystem closed its output before completing the transfer: {error}")
    } else {
        format!("could not {action} the SSH subsystem stream: {error}")
    };
    io::Error::new(kind, Interrupted(message))
}

pub(crate) fn is_interruption(mut error: &(dyn std::error::Error + 'static)) -> bool {
    loop {
        if error.is::<Interrupted>()
            || error
                .downcast_ref::<io::Error>()
                .and_then(io::Error::get_ref)
                .is_some_and(|cause| cause.is::<Interrupted>())
        {
            return true;
        }
        let Some(cause) = error.source() else {
            return false;
        };
        error = cause;
    }
}

pub(super) struct SshPipe<T>(T);

impl<T: Read> Read for SshPipe<T> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.0
            .read(bytes)
            .map_err(|error| ssh_pipe_error("read from", error))
    }

    fn read_exact(&mut self, bytes: &mut [u8]) -> io::Result<()> {
        self.0
            .read_exact(bytes)
            .map_err(|error| ssh_pipe_error("read from", error))
    }
}

impl<T: Write> Write for SshPipe<T> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .write(bytes)
            .map_err(|error| ssh_pipe_error("write to", error))
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0
            .write_all(bytes)
            .map_err(|error| ssh_pipe_error("write to", error))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0
            .flush()
            .map_err(|error| ssh_pipe_error("write to", error))
    }
}

pub(super) type SshInput = SshPipe<BufReader<ChildStdout>>;
pub(super) type SshOutput = SshPipe<BufWriter<ChildStdin>>;
type Session = stream::DeltaSession<SshInput, SshOutput>;

struct SessionOwner {
    stream: Session,
    monitor: SshMonitor,
}

pub(super) struct Reuse {
    rounds: u8,
    active: Option<SessionOwner>,
}

pub(super) struct DeltaLink<'a> {
    pub endpoint: Endpoint<'a>,
    pub reuse: &'a mut Reuse,
}

impl Reuse {
    pub(super) fn new(rounds: u8) -> Self {
        Self {
            rounds,
            active: None,
        }
    }

    fn open(
        &mut self,
        endpoint: Endpoint<'_>,
        limits: Limits,
        started: Instant,
    ) -> Result<&mut Session> {
        if self
            .active
            .as_ref()
            .is_some_and(|owner| !owner.stream.can_round_after(Duration::ZERO))
        {
            self.close();
        }
        if self.active.is_none() {
            let (input, output, monitor) = start_ssh(endpoint, limits, started)?;
            let stream = Session::connect(input, output, self.rounds, remaining(limits, started)?)?;
            self.active = Some(SessionOwner { stream, monitor });
        }
        Ok(&mut self.active.as_mut().expect("active SSH session").stream)
    }

    fn round<T>(
        &mut self,
        endpoint: Endpoint<'_>,
        limits: Limits,
        started: Instant,
        operation: impl FnOnce(&mut Session) -> Result<T>,
    ) -> Result<T> {
        let session = self.open(endpoint, limits, started)?;
        let result = operation(session);
        if session.lease_expired()
            && result.as_ref().is_err_and(|error| {
                matches!(
                    error.downcast_ref::<Error>(),
                    Some(Error::Limit("transfer duration" | "delta session duration"))
                )
            })
        {
            return Err(Interrupted("SSH session lease expired during a round".into()).into());
        }
        result
    }

    pub(super) fn wait_for(&mut self, delay: Duration) {
        // Leave time for a bounded close and for the next request to arrive.
        if self.active.as_ref().is_some_and(|owner| {
            !owner
                .stream
                .can_round_after(delay.saturating_add(Duration::from_secs(1)))
        }) {
            self.close();
        }
    }

    pub(super) fn abort(&mut self) {
        self.active = None;
    }

    pub(super) fn close(&mut self) {
        if let Some(SessionOwner {
            stream,
            mut monitor,
        }) = self.active.take()
        {
            // Completed rounds have their own framing and checksums. A close
            // failure between rounds does not change their local outcomes.
            let _ = monitor.complete(stream.finish().is_ok());
        }
    }
}

struct SshMonitor {
    complete: mpsc::Sender<bool>,
    worker: Option<thread::JoinHandle<io::Result<ExitStatus>>>,
}

impl SshMonitor {
    fn complete(&mut self, success: bool) -> Result<()> {
        if let Some(worker) = self.worker.take() {
            let _ = self.complete.send(success);
            let status = worker.join().map_err(|_| "SSH process monitor failed")??;
            if success && !status.success() {
                return Err(
                    Interrupted(format!("SSH transfer subsystem exited with {status}")).into(),
                );
            }
        }
        Ok(())
    }
}

impl Drop for SshMonitor {
    fn drop(&mut self) {
        let _ = self.complete(false);
    }
}

pub(super) fn with_ssh<T>(
    endpoint: Endpoint<'_>,
    limits: Limits,
    started: Instant,
    operation: impl FnOnce(SshInput, SshOutput) -> Result<T>,
) -> Result<T> {
    let (input, output, mut monitor) = start_ssh(endpoint, limits, started)?;
    match operation(input, output) {
        Ok(value) => {
            monitor.complete(true)?;
            Ok(value)
        }
        Err(error) => {
            // An error while joining or aborting SSH cannot replace a local
            // validation or storage error that caused the stream to stop.
            if let Err(cleanup) = monitor.complete(false)
                && is_interruption(error.as_ref())
                && is_interruption(cleanup.as_ref())
            {
                return Err(cleanup);
            }
            Err(error)
        }
    }
}

fn start_ssh(
    endpoint: Endpoint<'_>,
    limits: Limits,
    started: Instant,
) -> Result<(SshInput, SshOutput, SshMonitor)> {
    if !valid_ssh_name(endpoint.host) || !valid_ssh_name(endpoint.subsystem) {
        return Err(Error::Invalid("expected an SSH host alias and subsystem name".into()).into());
    }
    let mut command = Command::new("ssh");
    command.args([
        "-T",
        "-s",
        "-o",
        "BatchMode=yes",
        "-o",
        "PreferredAuthentications=publickey",
        "-o",
        "PubkeyAuthentication=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "VerifyHostKeyDNS=no",
        "-o",
        "CheckHostIP=no",
        "-o",
        "AddKeysToAgent=no",
        "-o",
        "UpdateHostKeys=no",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "ForwardAgent=no",
        "-o",
        "ForwardX11=no",
        "-o",
        "PermitLocalCommand=no",
        "-o",
        "ControlMaster=no",
        "-o",
        "ControlPath=none",
        "-o",
        "ForkAfterAuthentication=no",
        "-o",
        "StdinNull=no",
        "-o",
        "EscapeChar=none",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=5",
        "-o",
        "ServerAliveCountMax=3",
    ]);
    if let Some(config) = endpoint.config {
        command.arg("-F").arg(config);
    }
    remaining(limits, started)?;
    let mut child = command
        .arg("--")
        .arg(endpoint.host)
        .arg(endpoint.subsystem)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let input = child.stdout.take().expect("piped SSH stdout");
    let output = child.stdin.take().expect("piped SSH stdin");
    let (complete, waiting) = mpsc::channel();
    let worker = thread::spawn(move || wait_ssh(child, waiting, limits, started));
    Ok((
        SshPipe(BufReader::with_capacity(64 * 1024, input)),
        SshPipe(BufWriter::with_capacity(8 * 1024, output)),
        SshMonitor {
            complete,
            worker: Some(worker),
        },
    ))
}

fn wait_ssh(
    mut child: Child,
    waiting: mpsc::Receiver<bool>,
    limits: Limits,
    started: Instant,
) -> io::Result<ExitStatus> {
    let remaining_time = || limits.max_duration.saturating_sub(started.elapsed());
    match waiting.recv_timeout(remaining_time()) {
        Ok(false) | Err(RecvTimeoutError::Disconnected) => {
            let _ = child.kill();
            return child.wait();
        }
        Ok(true) => loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            let left = remaining_time();
            if left.is_zero() {
                break;
            }
            thread::sleep(left.min(Duration::from_millis(10)));
        },
        Err(RecvTimeoutError::Timeout) => {}
    }
    let _ = child.kill();
    child.wait()?;
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        Interrupted("SSH transfer duration exceeded".into()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_ssh_reply_explains_the_interruption_and_remains_retryable() {
        let mut input = SshPipe(&b"partial"[..]);
        let error = input.read_exact(&mut [0; 8]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert!(is_interruption(&error));
        assert!(
            error
                .to_string()
                .contains("SSH subsystem closed its output")
        );
        assert!(!is_interruption(&Error::Invalid("wrong project".into())));
    }
}
