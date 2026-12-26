// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! One cancellable baseline verification per editor connection.
use super::{EditState, PENDING_BYTES, ProcessClock, invalid, require_incremental};
use bimv_core::{
    ContentId, Error, Repository, Result,
    adapter::{
        Cancellation, Clock, OperationContext, OperationLimits,
        native::{RecordEditSession, read_revision_declaration},
        session::SessionPendingLimits,
    },
};
use serde::Serialize;
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
    },
    thread::{self, Scope},
    time::Instant,
};

pub(super) fn open_edit<'repo>(
    repo: &'repo Repository,
    branch: &str,
    revision: ContentId,
    mut limits: OperationLimits,
    cancellation: &dyn Cancellation,
    progress: impl FnMut(usize),
) -> Result<RecordEditSession<'repo>> {
    let clock = ProcessClock(Instant::now());
    if repo.head(branch)? != Some(revision) {
        return Err(Error::HeadChanged);
    }
    let expected = {
        let probe_limits = OperationLimits {
            max_duration: limits.max_duration,
            ..OperationLimits::default()
        };
        let mut probe = OperationContext::new(probe_limits, &clock, cancellation)?;
        let (id, declaration) = read_revision_declaration(repo, revision, &mut probe)?
            .ok_or_else(|| invalid("missing generic adapter declaration"))?;
        require_incremental(&declaration)?;
        id
    };
    limits.max_duration = limits
        .max_duration
        .checked_sub(clock.now())
        .ok_or(Error::Limit("adapter duration"))?;
    let mut cx = OperationContext::new(limits, &clock, cancellation)?;
    let session = RecordEditSession::open_head_with_progress(
        repo,
        branch.into(),
        revision,
        SessionPendingLimits {
            max_leases: 1,
            max_bytes: PENDING_BYTES,
        },
        &mut cx,
        progress,
    )?;
    if session.declaration_id() != expected {
        return Err(Error::Integrity(
            "baseline adapter declaration changed".into(),
        ));
    }
    Ok(session)
}

#[derive(Default)]
struct Observation {
    cancelled: AtomicBool,
    verified_records: AtomicUsize,
}

impl Cancellation for Observation {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

struct Work {
    revision: ContentId,
    observation: Arc<Observation>,
}

struct Job {
    id: u64,
    work: Work,
}

#[derive(Serialize)]
pub(super) struct Info {
    job: u64,
    revision: ContentId,
    verified_records: usize,
    #[serde(flatten)]
    state: State,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum State {
    Running,
    Cancelling,
    Cancelled,
    Opened { session: EditState },
}

impl Job {
    fn info(&self, state: State) -> Info {
        Info {
            job: self.id,
            revision: self.work.revision,
            verified_records: self
                .work
                .observation
                .verified_records
                .load(Ordering::Relaxed),
            state,
        }
    }

    fn in_progress(&self) -> Info {
        self.info(if self.work.observation.is_cancelled() {
            State::Cancelling
        } else {
            State::Running
        })
    }
}

type Outcome<'repo> = Result<RecordEditSession<'repo>>;

pub(super) struct Jobs<'repo> {
    send: SyncSender<Work>,
    receive: Receiver<Outcome<'repo>>,
    current: Option<Job>,
}

impl<'repo> Jobs<'repo> {
    pub(super) fn new<'scope>(
        scope: &'scope Scope<'scope, 'repo>,
        repo: &'repo Repository,
        branch: &'repo str,
        limits: OperationLimits,
    ) -> io::Result<Self> {
        let (send, requests) = sync_channel::<Work>(1);
        let (completed, receive) = sync_channel(1);
        thread::Builder::new()
            .name("bimv-editor-open".into())
            .spawn_scoped(scope, move || {
                while let Ok(work) = requests.recv() {
                    let result = open_edit(
                        repo,
                        branch,
                        work.revision,
                        limits,
                        &*work.observation,
                        |records| {
                            work.observation
                                .verified_records
                                .store(records, Ordering::Relaxed);
                        },
                    );
                    if completed.send(result).is_err() {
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

    pub(super) fn in_progress(&self) -> bool {
        self.current.is_some()
    }

    pub(super) fn start(&mut self, id: u64, revision: ContentId) -> Result<Info> {
        if self.in_progress() {
            return Err(invalid("an edit opening is already in progress"));
        }
        let observation = Arc::new(Observation::default());
        self.send
            .try_send(Work {
                revision,
                observation: observation.clone(),
            })
            .map_err(|_| invalid("editor opening worker unavailable"))?;
        Ok(self
            .current
            .insert(Job {
                id,
                work: Work {
                    revision,
                    observation,
                },
            })
            .in_progress())
    }

    fn job(&self, id: u64) -> Result<&Job> {
        self.current
            .as_ref()
            .filter(|job| job.id == id)
            .ok_or_else(|| invalid("unknown edit opening job"))
    }

    pub(super) fn cancel(&self, id: u64) -> Result<Info> {
        let job = self.job(id)?;
        job.work
            .observation
            .cancelled
            .store(true, Ordering::Relaxed);
        Ok(job.in_progress())
    }

    pub(super) fn poll(
        &mut self,
        repo: &Repository,
        branch: &str,
        id: u64,
        active: &mut Option<RecordEditSession<'repo>>,
    ) -> Result<Info> {
        let job = self.job(id)?;
        let outcome = match self.receive.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return Ok(job.in_progress()),
            Err(TryRecvError::Disconnected) => Err(invalid("editor opening worker disconnected")),
        };
        let job = self.current.take().expect("selected opening job");
        let cancelled = job.work.observation.is_cancelled();
        let session = match outcome {
            Err(error) if super::terminal_error(&error) => return Err(error),
            _ if cancelled => return Ok(job.info(State::Cancelled)),
            Ok(session) => session,
            Err(error) => return Err(error),
        };
        if repo.head(branch)? != Some(job.work.revision) {
            return Err(Error::HeadChanged);
        }
        if active.is_some() {
            return Err(invalid("an edit session is already open"));
        }
        let state = EditState::new(&session);
        *active = Some(session);
        Ok(job.info(State::Opened { session: state }))
    }
}

impl Drop for Jobs<'_> {
    fn drop(&mut self) {
        if let Some(job) = &self.current {
            job.work
                .observation
                .cancelled
                .store(true, Ordering::Relaxed);
        }
    }
}
