// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! One cancellable baseline verification per editor connection.
use super::{EditState, Intake, PENDING_BYTES, ProcessClock, invalid, require_incremental};
use bimv_core::{
    ContentId, DeltaImport, Error, Receipt, Repository, Result,
    adapter::{
        Cancellation, Clock, OperationContext, OperationLimits, RecordBatch,
        native::{
            NativeRecordSnapshot, RecordEditSession, prepare_record_batch,
            read_revision_declaration, recover_prepared_record_batch,
            recover_retained_record_batch,
        },
        session::SessionPendingLimits,
    },
};
use bimv_exchange::transfer::PreparedDelta;
use serde::Serialize;
use std::{
    io,
    path::PathBuf,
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

pub(super) fn recover_edit(
    repo: &Repository,
    batch: &RecordBatch,
    baseline_limits: OperationLimits,
    cancellation: &dyn Cancellation,
    progress: impl FnMut(usize),
) -> Result<Option<Receipt>> {
    let clock = ProcessClock(Instant::now());
    let caps = repo.local_draft_capabilities()?;
    let mut batch_cx = OperationContext::new(OperationLimits::default(), &clock, cancellation)?;
    if let Some(receipt) = recover_retained_record_batch(repo, batch, caps, &mut batch_cx)? {
        return Ok(Some(receipt));
    }
    let (declaration_id, declaration) = read_revision_declaration(repo, batch.base, &mut batch_cx)?
        .ok_or_else(|| invalid("missing generic adapter declaration"))?;
    if declaration_id != batch.declaration {
        return Err(invalid("adapter batch baseline or declaration mismatch"));
    }
    require_incremental(&declaration)?;
    let mut cx = OperationContext::new(baseline_limits, &clock, cancellation)?;
    let snapshot = NativeRecordSnapshot::open_with_progress(repo, batch.base, &mut cx, progress)?;
    let request = prepare_record_batch(&snapshot, batch, &mut batch_cx)?;
    recover_prepared_record_batch(repo, &request, caps, &batch_cx)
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Open,
    Recover,
    Export,
    Delta,
    DeltaImport,
}

enum Operation {
    Open(ContentId),
    Recover(RecordBatch),
    RecoverFile {
        directory: PathBuf,
        digest: ContentId,
        revision: ContentId,
    },
    PrepareDelta {
        transfer: ContentId,
        checksum: ContentId,
        revision: ContentId,
    },
    ImportDelta(Box<PreparedDelta>),
    Export {
        revision: ContentId,
        declaration: ContentId,
        outbox: super::projection::Outbox,
    },
}

struct Work {
    operation: Operation,
    observation: Arc<Observation>,
}

struct Job {
    id: u64,
    revision: ContentId,
    kind: Kind,
    observation: Arc<Observation>,
}

#[derive(Serialize)]
pub(super) struct WorkingHeadObservation {
    pub branch: String,
    pub head: Option<ContentId>,
}

#[derive(Serialize)]
pub(super) struct Info {
    job: u64,
    revision: ContentId,
    verified_records: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_head_before_import: Option<WorkingHeadObservation>,
    #[serde(flatten)]
    state: State,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum State {
    Running,
    Cancelling,
    Cancelled,
    DeltaReady,
    DeltaImported {
        delta: Box<DeltaImport>,
    },
    Opened {
        session: EditState,
    },
    Recovered {
        receipt: Option<Receipt>,
        semantically_validated: bool,
    },
    Exported {
        projection: super::projection::Exported,
    },
}

impl Job {
    fn info(&self, state: State) -> Info {
        Info {
            job: self.id,
            revision: self.revision,
            verified_records: self.observation.verified_records.load(Ordering::Relaxed),
            working_head_before_import: None,
            state,
        }
    }

    fn in_progress(&self) -> Info {
        self.info(if self.observation.is_cancelled() {
            State::Cancelling
        } else {
            State::Running
        })
    }
}

enum Outcome<'repo> {
    Opened(Box<RecordEditSession<'repo>>),
    Recovered(Option<Receipt>),
    DeltaReady(Box<PreparedDelta>),
    DeltaImported(Box<DeltaImport>),
    Exported(super::projection::Exported),
}

pub(super) struct Jobs<'repo> {
    send: SyncSender<Work>,
    receive: Receiver<Result<Outcome<'repo>>>,
    current: Option<Job>,
}

impl<'repo> Jobs<'repo> {
    pub(super) fn new<'scope>(
        scope: &'scope Scope<'scope, 'repo>,
        repo: &'repo Repository,
        branch: Option<&'repo str>,
        intake: Option<&'repo Intake>,
        limits: OperationLimits,
    ) -> io::Result<Self> {
        let (send, requests) = sync_channel::<Work>(1);
        let (completed, receive) = sync_channel(1);
        thread::Builder::new()
            .name("bimv-editor-open".into())
            .spawn_scoped(scope, move || {
                while let Ok(work) = requests.recv() {
                    let progress = |records| {
                        work.observation
                            .verified_records
                            .store(records, Ordering::Relaxed);
                    };
                    let cancel = &*work.observation;
                    let result = match work.operation {
                        Operation::Open(revision) => branch
                            .ok_or_else(|| invalid("editor has no working branch"))
                            .and_then(|branch| {
                                open_edit(repo, branch, revision, limits, cancel, progress)
                            })
                            .map(Box::new)
                            .map(Outcome::Opened),
                        Operation::Recover(batch) => {
                            recover_edit(repo, &batch, limits, cancel, progress)
                                .map(Outcome::Recovered)
                        }
                        Operation::RecoverFile {
                            directory,
                            digest,
                            revision,
                        } => (|| {
                            if cancel.is_cancelled() {
                                return Err(io::Error::from(io::ErrorKind::Interrupted).into());
                            }
                            let wire = super::read_batch_file(&directory, digest, cancel)?;
                            if wire.base != revision {
                                return Err(invalid(
                                    "edit batch file revision differs from recovery request",
                                ));
                            }
                            let branch =
                                branch.ok_or_else(|| invalid("editor has no working branch"))?;
                            let batch = wire.into_batch(repo.project(), branch);
                            recover_edit(repo, &batch, limits, cancel, progress)
                                .map(Outcome::Recovered)
                        })(),
                        Operation::PrepareDelta {
                            transfer,
                            checksum,
                            revision,
                        } => (|| {
                            if cancel.is_cancelled() {
                                return Err(io::Error::from(io::ErrorKind::Interrupted).into());
                            }
                            let intake = intake.ok_or_else(|| {
                                invalid("editor was launched without a receive cache")
                            })?;
                            let prepared =
                                intake.prepare(repo.project(), transfer, checksum, cancel)?;
                            if prepared.head() != revision {
                                return Err(invalid(
                                    "cached delta revision differs from preparation request",
                                ));
                            }
                            Ok(Outcome::DeltaReady(Box::new(prepared)))
                        })(),
                        Operation::ImportDelta(prepared) => {
                            super::publish_prepared_delta(*prepared, repo)
                                .map(Box::new)
                                .map(Outcome::DeltaImported)
                        }
                        Operation::Export {
                            revision,
                            declaration,
                            outbox,
                        } => outbox
                            .export_cancellable(
                                repo,
                                revision,
                                declaration,
                                limits,
                                cancel,
                                progress,
                            )
                            .map(Outcome::Exported),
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

    pub(super) fn in_progress(&self) -> bool {
        self.current.is_some()
    }

    pub(super) fn start(&mut self, id: u64, revision: ContentId) -> Result<Info> {
        self.start_operation(id, Operation::Open(revision))
    }

    pub(super) fn start_recovery(&mut self, id: u64, batch: RecordBatch) -> Result<Info> {
        self.start_operation(id, Operation::Recover(batch))
    }

    pub(super) fn start_file_recovery(
        &mut self,
        id: u64,
        directory: PathBuf,
        digest: ContentId,
        revision: ContentId,
    ) -> Result<Info> {
        self.start_operation(
            id,
            Operation::RecoverFile {
                directory,
                digest,
                revision,
            },
        )
    }

    pub(super) fn start_delta(
        &mut self,
        id: u64,
        transfer: ContentId,
        checksum: ContentId,
        revision: ContentId,
    ) -> Result<Info> {
        self.start_operation(
            id,
            Operation::PrepareDelta {
                transfer,
                checksum,
                revision,
            },
        )
    }

    pub(super) fn importing_delta(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|job| job.kind == Kind::DeltaImport)
    }

    pub(super) fn start_delta_import(
        &mut self,
        id: u64,
        prepared: Box<PreparedDelta>,
    ) -> Result<Info> {
        self.start_operation(id, Operation::ImportDelta(prepared))
    }

    pub(super) fn start_export(
        &mut self,
        id: u64,
        revision: ContentId,
        declaration: ContentId,
        outbox: super::projection::Outbox,
    ) -> Result<Info> {
        self.start_operation(
            id,
            Operation::Export {
                revision,
                declaration,
                outbox,
            },
        )
    }

    fn start_operation(&mut self, id: u64, operation: Operation) -> Result<Info> {
        if self.in_progress() {
            return Err(invalid("an editor baseline job is already in progress"));
        }
        let (revision, kind) = match &operation {
            Operation::Open(revision) => (*revision, Kind::Open),
            Operation::Recover(batch) => (batch.base, Kind::Recover),
            Operation::RecoverFile { revision, .. } => (*revision, Kind::Recover),
            Operation::Export { revision, .. } => (*revision, Kind::Export),
            Operation::PrepareDelta { revision, .. } => (*revision, Kind::Delta),
            Operation::ImportDelta(prepared) => (prepared.head(), Kind::DeltaImport),
        };
        let observation = Arc::new(Observation::default());
        self.send
            .try_send(Work {
                operation,
                observation: observation.clone(),
            })
            .map_err(|_| invalid("editor baseline worker unavailable"))?;
        Ok(self
            .current
            .insert(Job {
                id,
                revision,
                kind,
                observation,
            })
            .in_progress())
    }

    fn job(&self, id: u64, kind: Kind) -> Result<&Job> {
        self.current
            .as_ref()
            .filter(|job| job.id == id && job.kind == kind)
            .ok_or_else(|| invalid("unknown editor baseline job"))
    }

    pub(super) fn cancel(&self, id: u64) -> Result<Info> {
        self.cancel_job(id, Kind::Open)
    }

    pub(super) fn cancel_recovery(&self, id: u64) -> Result<Info> {
        self.cancel_job(id, Kind::Recover)
    }

    pub(super) fn cancel_export(&self, id: u64) -> Result<Info> {
        self.cancel_job(id, Kind::Export)
    }

    pub(super) fn cancel_delta(&self, id: u64) -> Result<Info> {
        self.cancel_job(id, Kind::Delta)
    }

    fn cancel_job(&self, id: u64, kind: Kind) -> Result<Info> {
        let job = self.job(id, kind)?;
        job.observation.cancelled.store(true, Ordering::Relaxed);
        Ok(job.in_progress())
    }

    fn collect(&mut self, id: u64, kind: Kind) -> Result<(Info, Option<Outcome<'repo>>)> {
        let job = self.job(id, kind)?;
        let outcome = match self.receive.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return Ok((job.in_progress(), None)),
            Err(TryRecvError::Disconnected) => Err(invalid("editor baseline worker disconnected")),
        };
        let job = self.current.take().expect("selected baseline job");
        match outcome {
            Err(error) if super::terminal_error(&error) => Err(error),
            // Once the file was published, a late cancellation must still
            // report its receipt so the host can track the output.
            Ok(outcome @ (Outcome::Exported(_) | Outcome::DeltaImported(_))) => {
                Ok((job.in_progress(), Some(outcome)))
            }
            _ if job.observation.is_cancelled() => Ok((job.info(State::Cancelled), None)),
            Ok(outcome) => Ok((job.in_progress(), Some(outcome))),
            Err(error) => Err(error),
        }
    }

    pub(super) fn poll(
        &mut self,
        repo: &Repository,
        branch: &str,
        id: u64,
        active: &mut Option<RecordEditSession<'repo>>,
    ) -> Result<Info> {
        let (mut info, outcome) = self.collect(id, Kind::Open)?;
        let Some(Outcome::Opened(session)) = outcome else {
            debug_assert!(outcome.is_none());
            return Ok(info);
        };
        if repo.head(branch)? != Some(info.revision) {
            return Err(Error::HeadChanged);
        }
        if active.is_some() {
            return Err(invalid("an edit session is already open"));
        }
        info.state = State::Opened {
            session: EditState::new(&session),
        };
        *active = Some(*session);
        Ok(info)
    }

    pub(super) fn poll_recovery(&mut self, id: u64) -> Result<Info> {
        let (mut info, outcome) = self.collect(id, Kind::Recover)?;
        if let Some(Outcome::Recovered(receipt)) = outcome {
            info.state = State::Recovered {
                receipt,
                semantically_validated: false,
            };
        } else {
            debug_assert!(outcome.is_none());
        }
        Ok(info)
    }
    pub(super) fn poll_delta(
        &mut self,
        id: u64,
        prepared: &mut Option<(u64, Box<PreparedDelta>)>,
    ) -> Result<Info> {
        let (mut info, outcome) = self.collect(id, Kind::Delta)?;
        if let Some(Outcome::DeltaReady(delta)) = outcome {
            *prepared = Some((id, delta));
            info.state = State::DeltaReady;
        } else {
            debug_assert!(outcome.is_none());
        }
        Ok(info)
    }

    pub(super) fn poll_delta_import(&mut self, repo: &Repository, id: u64) -> Result<Info> {
        let (mut info, outcome) = self.collect(id, Kind::DeltaImport)?;
        if let Some(Outcome::DeltaImported(delta)) = outcome {
            repo.check_storage_health()?;
            info.state = State::DeltaImported { delta };
        } else {
            debug_assert!(outcome.is_none());
        }
        Ok(info)
    }

    pub(super) fn poll_export(&mut self, id: u64) -> Result<Info> {
        let (mut info, outcome) = self.collect(id, Kind::Export)?;
        if let Some(Outcome::Exported(projection)) = outcome {
            info.state = State::Exported { projection };
        } else {
            debug_assert!(outcome.is_none());
        }
        Ok(info)
    }
}

impl Drop for Jobs<'_> {
    fn drop(&mut self) {
        if let Some(job) = &self.current {
            job.observation.cancelled.store(true, Ordering::Relaxed);
        }
    }
}
