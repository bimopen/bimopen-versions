// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! One bounded, read-only transfer-cache observation per editor connection.
use super::{Intake, error_code, invalid};
use bimv_core::{ContentId, ProjectId, Result};
use bimv_exchange::transfer::CacheListReport;
use serde::Serialize;
use std::{
    io,
    sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
    thread::{self, Scope},
};

struct Work {
    after: Option<ContentId>,
    limit: u16,
}

#[derive(Clone, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum State {
    Running,
    Ready { cache: CacheListReport },
    Failed { code: &'static str, error: String },
}

#[derive(Clone, Serialize)]
pub(super) struct Info {
    job: u64,
    #[serde(flatten)]
    state: State,
}

pub(super) struct Jobs {
    send: SyncSender<Work>,
    receive: Receiver<Result<CacheListReport>>,
    current: Option<Info>,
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
                while let Ok(Work { after, limit }) = requests.recv() {
                    if completed.send(intake.list(project, after, limit)).is_err() {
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
        let Some(info) = self
            .current
            .as_mut()
            .filter(|info| matches!(info.state, State::Running))
        else {
            return;
        };
        info.state = match self.receive.try_recv() {
            Ok(Ok(cache)) => State::Ready { cache },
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
            .is_some_and(|info| matches!(info.state, State::Running))
        {
            return Err(invalid("a cache observation is already running"));
        }
        self.send
            .try_send(Work { after, limit })
            .map_err(|_| invalid("editor cache worker is unavailable"))?;
        let info = Info {
            job,
            state: State::Running,
        };
        self.current = Some(info.clone());
        Ok(info)
    }

    pub(super) fn status(&mut self, job: u64) -> Result<Info> {
        self.refresh();
        self.current
            .as_ref()
            .filter(|info| info.job == job)
            .cloned()
            .ok_or_else(|| invalid("unknown cache observation"))
    }
}
