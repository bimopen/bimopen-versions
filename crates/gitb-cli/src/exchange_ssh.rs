// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! OpenSSH adapter for the bounded transfer stream. No repository authority
//! or project authorship is inferred from SSH authentication.

use super::{Result, initialize_cache, manifest_file, remaining};
use gitb_core::{ContentId, Error};
use gitb_exchange::transfer::{Limits, Sender, stream};
use std::{
    io::{self, BufReader, BufWriter},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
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
        let result = (|| {
            let (manifest, _) = manifest_file(manifest, limits, started)?;
            let sender = Sender::open(artifact, manifest, remaining(limits, started)?)?;
            Ok(stream::serve(
                BufReader::with_capacity(64 * 1024, io::stdin().lock()),
                BufWriter::with_capacity(64 * 1024, io::stdout().lock()),
                sender,
                remaining(limits, started)?,
            )?)
        })();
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

pub(super) struct Fetch<'a> {
    pub host: &'a str,
    pub subsystem: &'a str,
    pub config: Option<&'a Path>,
    pub cache: &'a Path,
    pub expected_manifest: ContentId,
    pub max_chunks: usize,
}

pub(super) fn fetch(
    request: Fetch<'_>,
    limits: Limits,
    started: Instant,
) -> Result<stream::DownloadReport> {
    if !valid_ssh_name(request.host) || !valid_ssh_name(request.subsystem) {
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
    if let Some(config) = request.config {
        command.arg("-F").arg(config);
    }
    remaining(limits, started)?;
    let mut child = command
        .arg("--")
        .arg(request.host)
        .arg(request.subsystem)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let input = child.stdout.take().expect("piped SSH stdout");
    let output = child.stdin.take().expect("piped SSH stdin");
    let (complete, waiting) = mpsc::channel();
    thread::scope(|scope| {
        let monitor = scope.spawn(move || wait_ssh(child, waiting, limits, started));
        let result = (|| -> Result<_> {
            let download = stream::Download::connect(
                BufReader::with_capacity(64 * 1024, input),
                BufWriter::with_capacity(8 * 1024, output),
                request.expected_manifest,
                remaining(limits, started)?,
            )?;
            initialize_cache(request.cache)?;
            Ok(download.receive(request.cache, request.max_chunks)?)
        })();
        let _ = complete.send(result.is_ok());
        let status = monitor.join().map_err(|_| "SSH process monitor failed")??;
        let report = result?;
        if !status.success() {
            return Err(format!("SSH transfer subsystem exited with {status}").into());
        }
        Ok(report)
    })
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
        "SSH transfer duration exceeded",
    ))
}
