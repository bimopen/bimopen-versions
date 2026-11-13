// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! One bounded read-only comparison worker per supervised editor connection.
use gitb_core::{
    ContentId, ElementId, Error, Repository, Result,
    adapter::{
        IdentityKind, OperationContext, ReconstructionKind, native::read_revision_declaration,
    },
    record_read::RecordChangeEvent,
    tree::{ChangeLimits, ChangeReport},
};
use serde::Serialize;
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
    },
    thread::{self, Scope},
    time::{Duration, Instant},
};

pub(super) const PAGE_ROWS: u16 = 1024;
pub(super) const MAX_CHANGES: usize = 100_000;
const SYNC_LIMITS: ChangeLimits = ChangeLimits {
    max_node_reads: 100_000,
    max_read_bytes: 16 << 20,
    max_changes: 4096,
    max_pending_work: 2048,
    max_work: 400_000,
};
pub(super) const SYNC_ROWS: usize = SYNC_LIMITS.max_changes;

pub(super) fn check_overlay_endpoints(
    repo: &Repository,
    before: ContentId,
    after: ContentId,
    expected: ContentId,
    cx: &mut OperationContext<'_>,
) -> Result<()> {
    for revision in [before, after] {
        let (actual, declaration) = read_revision_declaration(repo, revision, cx)?
            .ok_or_else(|| super::invalid("overlay endpoint has no adapter declaration"))?;
        if actual != expected {
            return Err(super::invalid("overlay adapter declaration does not match"));
        }
        if declaration.descriptor.identity == IdentityKind::RepresentationOnly
            || declaration.descriptor.reconstruction != ReconstructionKind::ExactRecords
        {
            return Err(super::invalid(
                "overlay requires an identity-bearing structured adapter",
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Serialize)]
pub(super) struct Change {
    element: ElementId,
    before: Option<ContentId>,
    after: Option<ContentId>,
}

#[derive(Serialize)]
pub(super) struct Comparison {
    report: ChangeReport,
    changes: Vec<Change>,
}

pub(super) fn synchronous(
    repo: &Repository,
    before: ContentId,
    after: ContentId,
) -> Result<Comparison> {
    collect(repo, before, after, SYNC_LIMITS, || Ok(()))
}

fn collect(
    repo: &Repository,
    before: ContentId,
    after: ContentId,
    limits: ChangeLimits,
    mut check: impl FnMut() -> Result<()>,
) -> Result<Comparison> {
    check()?;
    let mut changes = Vec::new();
    let report = repo.visit_changes_preflight(before, after, limits, |event| {
        check()?;
        if let RecordChangeEvent::Changed {
            element,
            before,
            after,
        } = event
        {
            changes
                .try_reserve(1)
                .map_err(|_| Error::Limit("editor comparison rows allocation"))?;
            changes.push(Change {
                element,
                before,
                after,
            });
        }
        Ok(())
    })?;
    check()?;
    Ok(Comparison { report, changes })
}

struct Work {
    before: ContentId,
    after: ContentId,
    cancel: Arc<AtomicBool>,
    duration: Duration,
}

enum Outcome {
    Cancelled,
    Ready(Comparison),
    Failed(Error),
}

fn compare(repo: &Repository, work: Work) -> Outcome {
    let started = Instant::now();
    let mut cancelled = false;
    let result = collect(
        repo,
        work.before,
        work.after,
        ChangeLimits {
            max_changes: MAX_CHANGES,
            ..ChangeLimits::default()
        },
        || {
            if work.cancel.load(Ordering::Relaxed) {
                cancelled = true;
                return Err(super::invalid("editor comparison cancelled"));
            }
            if started.elapsed() >= work.duration {
                return Err(Error::Limit("editor comparison duration"));
            }
            Ok(())
        },
    );
    match result {
        Ok(comparison) => Outcome::Ready(comparison),
        Err(_) if cancelled => Outcome::Cancelled,
        Err(error) => Outcome::Failed(error),
    }
}

pub(super) struct Jobs {
    send: SyncSender<Work>,
    receive: Receiver<Outcome>,
    current: Option<Job>,
}

struct Job {
    id: u64,
    before: ContentId,
    after: ContentId,
    cancel: Arc<AtomicBool>,
    state: State,
}

enum State {
    Running,
    Cancelled,
    Ready(Comparison),
    Failed(Failure),
}

#[derive(Clone, Serialize)]
struct Failure {
    code: &'static str,
    error: String,
}

#[derive(Serialize)]
pub(super) struct Info {
    job: u64,
    before: ContentId,
    after: ContentId,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    page: Option<Page>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<Failure>,
}

#[derive(Serialize)]
struct Page {
    report: ChangeReport,
    total_changes: usize,
    offset: usize,
    next_offset: Option<usize>,
    changes: Vec<Change>,
}

impl Job {
    fn info(&self) -> Info {
        let state = match self.state {
            State::Running if self.cancel.load(Ordering::Relaxed) => "cancelling",
            State::Running => "running",
            State::Cancelled => "cancelled",
            State::Ready(_) => "ready",
            State::Failed(_) => "failed",
        };
        Info {
            job: self.id,
            before: self.before,
            after: self.after,
            state,
            page: None,
            failure: match &self.state {
                State::Failed(failure) => Some(failure.clone()),
                _ => None,
            },
        }
    }
}

impl Jobs {
    pub(super) fn open<'scope, 'env>(
        scope: &'scope Scope<'scope, 'env>,
        repo: &'env Repository,
    ) -> io::Result<Self> {
        let (send, requests) = sync_channel(1);
        let (completed, receive) = sync_channel(1);
        thread::Builder::new()
            .name("gitb-editor-compare".into())
            .spawn_scoped(scope, move || {
                while let Ok(work) = requests.recv() {
                    if completed.send(compare(repo, work)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            send,
            receive,
            current: None,
        })
    }

    pub(super) fn refresh(&mut self) -> Result<()> {
        let Some(job) = self
            .current
            .as_mut()
            .filter(|job| matches!(job.state, State::Running))
        else {
            return Ok(());
        };
        job.state = match self.receive.try_recv() {
            Ok(Outcome::Cancelled) => State::Cancelled,
            Ok(Outcome::Ready(_)) if job.cancel.load(Ordering::Relaxed) => State::Cancelled,
            Ok(Outcome::Ready(result)) => State::Ready(result),
            Ok(Outcome::Failed(error)) if super::terminal_error(&error) => return Err(error),
            Ok(Outcome::Failed(error)) => State::Failed(Failure {
                code: super::error_code(&error),
                error: error.to_string().chars().take(1024).collect(),
            }),
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => State::Failed(Failure {
                code: "worker_disconnected",
                error: "editor comparison worker disconnected".into(),
            }),
        };
        Ok(())
    }

    pub(super) fn start(
        &mut self,
        id: u64,
        before: ContentId,
        after: ContentId,
        duration: Duration,
    ) -> Result<Info> {
        if self.current.is_some() {
            return Err(super::invalid(
                "discard the existing comparison before starting another",
            ));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.send
            .try_send(Work {
                before,
                after,
                cancel: cancel.clone(),
                duration,
            })
            .map_err(|_| super::invalid("editor comparison worker is unavailable"))?;
        Ok(self
            .current
            .insert(Job {
                id,
                before,
                after,
                cancel,
                state: State::Running,
            })
            .info())
    }

    fn job(&self, id: u64) -> Result<&Job> {
        self.current
            .as_ref()
            .filter(|job| job.id == id)
            .ok_or_else(|| super::invalid("unknown editor comparison job"))
    }

    pub(super) fn poll(&self, id: u64, offset: usize, limit: u16) -> Result<Info> {
        if !(1..=PAGE_ROWS).contains(&limit) {
            return Err(Error::Limit("editor comparison page size"));
        }
        let job = self.job(id)?;
        let mut info = job.info();
        if let State::Ready(result) = &job.state {
            let total = result.changes.len();
            if offset > total {
                return Err(super::invalid(
                    "editor comparison offset exceeds the change count",
                ));
            }
            let end = offset.saturating_add(usize::from(limit)).min(total);
            info.page = Some(Page {
                report: result.report,
                total_changes: total,
                offset,
                next_offset: (end < total).then_some(end),
                changes: result.changes[offset..end].to_vec(),
            });
        }
        Ok(info)
    }

    pub(super) fn cancel(&self, id: u64) -> Result<Info> {
        let job = self.job(id)?;
        if matches!(job.state, State::Running) {
            job.cancel.store(true, Ordering::Relaxed);
        }
        Ok(job.info())
    }

    pub(super) fn discard(&mut self, id: u64) -> Result<()> {
        if matches!(self.job(id)?.state, State::Running) {
            return Err(super::invalid(
                "wait for the comparison to stop before discarding it",
            ));
        }
        self.current = None;
        Ok(())
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        if let Some(job) = &self.current {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_cancellation_discards_success_but_keeps_fatal_evidence() {
        let (send, requests) = sync_channel(1);
        let (complete, receive) = sync_channel(1);
        let mut jobs = Jobs {
            send,
            receive,
            current: None,
        };
        let tip = ContentId::hash(b"revision");
        jobs.start(1, tip, tip, Duration::from_secs(1)).unwrap();
        let work = requests.recv().unwrap();
        assert!(!work.cancel.load(Ordering::Relaxed));
        assert_eq!(jobs.cancel(1).unwrap().state, "cancelling");
        assert!(work.cancel.load(Ordering::Relaxed));
        assert!(jobs.discard(1).is_err());
        complete
            .send(Outcome::Ready(Comparison {
                report: ChangeReport::default(),
                changes: Vec::new(),
            }))
            .unwrap();
        jobs.refresh().unwrap();
        let cancelled = jobs.poll(1, 0, 1).unwrap();
        assert_eq!(cancelled.state, "cancelled");
        assert!(cancelled.page.is_none());
        jobs.discard(1).unwrap();

        jobs.start(2, tip, tip, Duration::from_secs(1)).unwrap();
        requests.recv().unwrap();
        jobs.cancel(2).unwrap();
        complete
            .send(Outcome::Failed(Error::Integrity("fixture".into())))
            .unwrap();
        assert!(matches!(jobs.refresh(), Err(Error::Integrity(_))));
    }
}
