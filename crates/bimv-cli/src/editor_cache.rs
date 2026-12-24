// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! One bounded, read-only transfer-cache observation per editor connection.
use super::{Intake, error_code, invalid};
use bimv_core::{ContentId, Error, ProjectId, Result, adapter::Cancellation};
use bimv_exchange::transfer::{CacheListReport, CacheObservation};
use serde::Serialize;
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
    },
    thread::{self, Scope},
};

#[derive(Default)]
struct Cancel(AtomicBool);

impl Cancellation for Cancel {
    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

struct Work {
    after: Option<ContentId>,
    limit: u16,
    cancel: Arc<Cancel>,
}

#[derive(Clone, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum State {
    Running,
    Cancelling,
    Cancelled,
    Ready { cache: CacheListReport },
    Failed { code: &'static str, error: String },
}

#[derive(Clone, Serialize)]
pub(super) struct Info {
    job: u64,
    #[serde(flatten)]
    state: State,
}

struct Completed {
    observation: CacheObservation,
    first_page: CacheListReport,
}

struct Job {
    info: Info,
    cancel: Arc<Cancel>,
    observation: Option<CacheObservation>,
}

pub(super) struct Jobs {
    send: SyncSender<Work>,
    receive: Receiver<Result<Completed>>,
    current: Option<Job>,
}

impl Jobs {
    pub(super) fn open<'scope, 'env>(
        scope: &'scope Scope<'scope, 'env>,
        intake: &'env Intake,
        project: ProjectId,
    ) -> io::Result<Self> {
        let (send, requests) = sync_channel::<Work>(1);
        let (completed, receive) = sync_channel(1);
        thread::Builder::new()
            .name("bimv-editor-cache".into())
            .spawn_scoped(scope, move || {
                while let Ok(Work {
                    after,
                    limit,
                    cancel,
                }) = requests.recv()
                {
                    let result = if (1..=super::MAX_CACHE_PAGE_ROWS).contains(&limit) {
                        intake.observe(project, &*cancel).and_then(|observation| {
                            let first_page = observation.page(after, usize::from(limit))?;
                            Ok(Completed {
                                observation,
                                first_page,
                            })
                        })
                    } else {
                        Err(Error::Limit("cached delta page size"))
                    };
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

    fn refresh(&mut self) {
        let Some(job) = self
            .current
            .as_mut()
            .filter(|job| matches!(job.info.state, State::Running | State::Cancelling))
        else {
            return;
        };
        job.info.state = match self.receive.try_recv() {
            Ok(Ok(_)) if job.cancel.is_cancelled() => State::Cancelled,
            Ok(Err(Error::Io(error)))
                if job.cancel.is_cancelled() && error.kind() == io::ErrorKind::Interrupted =>
            {
                State::Cancelled
            }
            Ok(Ok(completed)) => {
                job.observation = Some(completed.observation);
                State::Ready {
                    cache: completed.first_page,
                }
            }
            Ok(Err(error)) => State::Failed {
                code: error_code(&error),
                error: error.to_string().chars().take(1024).collect(),
            },
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => State::Failed {
                code: "worker_disconnected",
                error: "editor cache worker disconnected".into(),
            },
        };
    }

    pub(super) fn start(&mut self, job: u64, after: Option<ContentId>, limit: u16) -> Result<Info> {
        self.refresh();
        if self
            .current
            .as_ref()
            .is_some_and(|job| matches!(job.info.state, State::Running | State::Cancelling))
        {
            return Err(invalid("a cache observation is already running"));
        }
        let cancel = Arc::new(Cancel::default());
        self.send
            .try_send(Work {
                after,
                limit,
                cancel: Arc::clone(&cancel),
            })
            .map_err(|_| invalid("editor cache worker is unavailable"))?;
        let info = Info {
            job,
            state: State::Running,
        };
        self.current = Some(Job {
            info: info.clone(),
            cancel,
            observation: None,
        });
        Ok(info)
    }

    pub(super) fn status(&mut self, job: u64) -> Result<Info> {
        self.refresh();
        self.current
            .as_ref()
            .filter(|current| current.info.job == job)
            .map(|current| current.info.clone())
            .ok_or_else(|| invalid("unknown cache observation"))
    }

    pub(super) fn page(&mut self, job: u64, after: Option<ContentId>, limit: u16) -> Result<Info> {
        self.refresh();
        let observation = self
            .current
            .as_ref()
            .filter(|current| current.info.job == job)
            .and_then(|current| current.observation.as_ref())
            .ok_or_else(|| invalid("cache observation is not ready or no longer retained"))?;
        let cache = observation.page(after, usize::from(limit))?;
        Ok(Info {
            job,
            state: State::Ready { cache },
        })
    }

    pub(super) fn cancel(&mut self, job: u64) -> Result<Info> {
        self.refresh();
        let current = self
            .current
            .as_mut()
            .filter(|current| current.info.job == job)
            .ok_or_else(|| invalid("unknown cache observation"))?;
        if matches!(current.info.state, State::Running) {
            current.cancel.0.store(true, Ordering::Relaxed);
            current.info.state = State::Cancelling;
        }
        Ok(current.info.clone())
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        if let Some(current) = &self.current {
            current.cancel.0.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_keeps_the_slot_until_the_worker_finishes() {
        let (send, requests) = sync_channel(1);
        let (completed, receive) = sync_channel(1);
        let mut jobs = Jobs {
            send,
            receive,
            current: None,
        };
        jobs.start(1, None, 1).unwrap();
        let work = requests.recv().unwrap();
        assert!(!work.cancel.is_cancelled());
        assert!(jobs.cancel(2).is_err());
        assert!(matches!(jobs.cancel(1).unwrap().state, State::Cancelling));
        assert!(work.cancel.is_cancelled());
        assert!(jobs.start(2, None, 1).is_err());
        completed
            .send(Err(io::Error::from(io::ErrorKind::Interrupted).into()))
            .unwrap();
        assert!(matches!(jobs.status(1).unwrap().state, State::Cancelled));
        jobs.start(2, None, 1).unwrap();
        let work = requests.recv().unwrap();
        drop(jobs);
        assert!(work.cancel.is_cancelled());
    }
}
