// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Foreground synchronization with bounded retry and one JSON event per pass.

use super::{DeltaSshArgs, PendingSync, Result, ssh};
use clap::Args;
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    thread,
    time::Duration,
};

#[derive(Args)]
pub(crate) struct WatchArgs {
    /// Delay between successful synchronization passes.
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u64).range(1..=3600))]
    interval_seconds: u64,
    /// Upper bound on the exponential delay after consecutive failures.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=3600))]
    max_backoff_seconds: u64,
    /// Stop at this many consecutive interruptions. Zero keeps retrying.
    #[arg(long, default_value_t = 8)]
    max_consecutive_failures: u32,
    /// Stop after this many passes, including failed attempts.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    attempts: Option<u64>,
}

fn emit(output: &mut impl Write, event: &Value) -> Result<()> {
    serde_json::to_writer(&mut *output, event)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

pub(super) fn run(args: &DeltaSshArgs, watch: WatchArgs) -> Result<()> {
    if watch.max_backoff_seconds < watch.interval_seconds {
        return Err("watch maximum backoff must be at least its interval".into());
    }
    if args.max_chunks_per_run == 0 {
        return Err("watch requires a positive payload chunk allowance".into());
    }

    let mut pending = PendingSync::new(args.resume);
    let mut attempt = 0u64;
    let mut failures = 0u32;
    let mut backoff = watch.interval_seconds;
    let stdout = io::stdout();
    loop {
        attempt = attempt.saturating_add(1);
        let last = watch.attempts == Some(attempt);
        let delay = match args.sync_once(&mut pending) {
            Ok(result) => {
                failures = 0;
                backoff = watch.interval_seconds;
                let delay = (!last).then_some(watch.interval_seconds);
                emit(
                    &mut stdout.lock(),
                    &json!({
                        "api_version": 1, "ok": true, "attempt": attempt, "result": result,
                        "retry_in_seconds": delay, "resume": pending.resume,
                    }),
                )?;
                delay
            }
            Err(error) => {
                failures = failures.saturating_add(1);
                let storage = crate::storage::error_code(error.as_ref());
                let interrupted = ssh::is_interruption(error.as_ref());
                let retry = (interrupted || storage == Some("storage_busy"))
                    && !last
                    && (watch.max_consecutive_failures == 0
                        || failures < watch.max_consecutive_failures);
                let delay = retry.then_some(backoff);
                emit(
                    &mut stdout.lock(),
                    &json!({
                        "api_version": 1, "ok": false, "attempt": attempt, "error": error.to_string(),
                        "code": storage.or(interrupted.then_some("ssh_interrupted")),
                        "retry_in_seconds": delay, "resume": pending.resume,
                    }),
                )?;
                if !retry {
                    return Err(error);
                }
                backoff = backoff.saturating_mul(2).min(watch.max_backoff_seconds);
                delay
            }
        };
        let Some(delay) = delay else {
            return Ok(());
        };
        thread::sleep(Duration::from_secs(delay));
    }
}
