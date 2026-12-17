//! Coordinates admission, work, and cleanup for an individual run.

use std::{
    collections::HashMap,
    fmt,
    num::NonZeroUsize,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
};

use super::{
    ActiveRun, AdmissionUnavailable, DEFAULT_MAX_ACTIVE_RUNS, RunAdmission, RunError, RunEvent,
    RunEventKind, RunId, RunOutcome, RunStatus, SessionId,
};

/// The result of running a worker or retrying its cleanup.
pub type RunResult<'a, W> =
    Result<RunOutcome, RunError<<W as RunWorker>::Error, CleanupRecovery<'a, W>>>;

/// A worker's read-only view of its cancellation request.
pub struct RunCancellation<'a>(&'a RunProgress);

impl RunCancellation<'_> {
    /// Returns whether the coordinator has requested cancellation.
    pub fn is_requested(&self) -> bool {
        self.0.status() == RunStatus::CancellationRequested
    }
}

struct RunProgress {
    run: ActiveRun,
    phase: Mutex<RunStatus>,
}

enum CancellationRequest {
    Accepted,
    AlreadyRequested,
    Unavailable,
}

impl RunProgress {
    fn new(run: ActiveRun) -> Self {
        Self {
            run,
            phase: Mutex::new(RunStatus::Working),
        }
    }

    fn status(&self) -> RunStatus {
        *self.lock_phase()
    }

    fn request_cancel(&self) -> CancellationRequest {
        let mut phase = self.lock_phase();
        match *phase {
            RunStatus::Working => {
                *phase = RunStatus::CancellationRequested;
                CancellationRequest::Accepted
            }
            RunStatus::CancellationRequested => CancellationRequest::AlreadyRequested,
            RunStatus::CleaningUp | RunStatus::AwaitingCleanupRetry => {
                CancellationRequest::Unavailable
            }
        }
    }

    fn set_status(&self, status: RunStatus) {
        *self.lock_phase() = status;
    }

    fn lock_phase(&self) -> MutexGuard<'_, RunStatus> {
        // A phase is replaced as a whole; no user code runs under this lock.
        self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Work and cleanup for one run.
pub trait RunWorker {
    /// The worker's failure details.
    type Error;

    /// Performs work and reports cancellation only after stopping at a safe point.
    fn run(&mut self, cancellation: &RunCancellation<'_>) -> Result<RunOutcome, Self::Error>;

    /// Finishes any remaining cleanup before the reservation can be released.
    fn cleanup(&mut self) -> Result<(), Self::Error>;
}

/// Coordinates run admission, cancellation, and cleanup within one process.
pub struct RunCoordinator {
    state: Mutex<RunState>,
    event_sink: Option<Box<dyn Fn(RunEvent) + Send + Sync>>,
}

struct RunState {
    admission: RunAdmission,
    progress_by_run: HashMap<RunId, Weak<RunProgress>>,
}

impl RunState {
    fn progress(&self, run_id: RunId) -> Option<Arc<RunProgress>> {
        self.progress_by_run.get(&run_id).and_then(Weak::upgrade)
    }
}

/// A run's identity, session, and observed phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveRun {
    run: ActiveRun,
    status: RunStatus,
}

impl LiveRun {
    /// Returns the run's ID.
    pub fn run_id(&self) -> RunId {
        self.run.run_id()
    }

    /// Returns the session reserved by the run.
    pub fn session_id(&self) -> SessionId {
        self.run.session_id()
    }

    /// Returns the phase observed when the run was listed.
    pub fn status(&self) -> RunStatus {
        self.status
    }
}

impl RunCoordinator {
    /// Creates an empty coordinator with the given run limit.
    pub fn new(max_active_runs: NonZeroUsize) -> Self {
        Self {
            state: Mutex::new(RunState {
                admission: RunAdmission::new(max_active_runs),
                progress_by_run: HashMap::new(),
            }),
            event_sink: None,
        }
    }

    /// Attaches a non-panicking event sink that may be called concurrently.
    pub fn with_event_sink(mut self, sink: impl Fn(RunEvent) + Send + Sync + 'static) -> Self {
        self.event_sink = Some(Box::new(sink));
        self
    }

    /// Reports the phase during work, cleanup, or while a recovery handle is held.
    pub fn status(&self, run_id: RunId) -> Result<Option<RunStatus>, AdmissionUnavailable> {
        let progress = self.lock_state()?.progress(run_id);
        Ok(progress.map(|progress| progress.status()))
    }

    /// Lists runs with observable phases in no particular order.
    pub fn live_runs(&self) -> Result<Vec<LiveRun>, AdmissionUnavailable> {
        let state = self.lock_state()?;
        let runs = state
            .admission
            .active_runs()
            .filter_map(|run| {
                let progress = state.progress(run.run_id())?;
                Some(LiveRun {
                    run,
                    status: progress.status(),
                })
            })
            .collect();
        Ok(runs)
    }

    /// Requests cancellation and reports whether the run was still accepting requests.
    pub fn request_cancel(&self, run_id: RunId) -> Result<bool, AdmissionUnavailable> {
        let progress = self.lock_state()?.progress(run_id);
        let Some(progress) = progress else {
            return Ok(false);
        };
        match progress.request_cancel() {
            CancellationRequest::Accepted => {
                self.emit(progress.run, RunEventKind::CancellationRequested);
                Ok(true)
            }
            CancellationRequest::AlreadyRequested => Ok(true),
            CancellationRequest::Unavailable => Ok(false),
        }
    }

    /// Admits a run and executes work and cleanup on the calling thread.
    pub fn run<'a, W: RunWorker>(
        &'a self,
        session_id: SessionId,
        run_id: RunId,
        worker: &'a mut W,
    ) -> RunResult<'a, W> {
        let progress = {
            let mut state = self
                .lock_state()
                .map_err(|_| RunError::AdmissionUnavailable)?;
            state
                .admission
                .admit(session_id, run_id)
                .map_err(RunError::Admission)?;
            let progress = Arc::new(RunProgress::new(ActiveRun { run_id, session_id }));
            state
                .progress_by_run
                .insert(run_id, Arc::downgrade(&progress));
            progress
        };

        self.emit(progress.run, RunEventKind::Admitted);
        let work = worker.run(&RunCancellation(&progress));
        CleanupRecovery {
            coordinator: self,
            worker,
            work,
            progress,
        }
        .retry()
    }

    fn emit(&self, run: ActiveRun, kind: RunEventKind) {
        if let Some(sink) = &self.event_sink {
            sink(RunEvent::new(run.run_id(), run.session_id(), kind));
        }
    }

    fn release(&self, run_id: RunId) -> Result<(), AdmissionUnavailable> {
        let mut state = self.lock_state()?;
        state.progress_by_run.remove(&run_id);
        let released = state.admission.release(run_id);
        debug_assert!(released, "the coordinator still owns the admitted run");
        Ok(())
    }

    fn lock_state(&self) -> Result<MutexGuard<'_, RunState>, AdmissionUnavailable> {
        self.state.lock().map_err(|_| AdmissionUnavailable)
    }
}

impl Default for RunCoordinator {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ACTIVE_RUNS)
    }
}

/// Holds the worker for cleanup retry; dropping it leaves the run reserved.
#[must_use = "retain the handle to retry cleanup"]
pub struct CleanupRecovery<'a, W: RunWorker> {
    coordinator: &'a RunCoordinator,
    worker: &'a mut W,
    work: Result<RunOutcome, W::Error>,
    progress: Arc<RunProgress>,
}

impl<'a, W: RunWorker> CleanupRecovery<'a, W> {
    /// Returns the original work result.
    pub fn work_result(&self) -> Result<RunOutcome, &W::Error> {
        self.work.as_ref().copied()
    }

    /// Retries cleanup without replaying work and releases the reservation on success.
    pub fn retry(self) -> RunResult<'a, W> {
        let run = self.progress.run;
        self.progress.set_status(RunStatus::CleaningUp);
        self.coordinator.emit(run, RunEventKind::CleanupStarted);
        if let Err(error) = self.worker.cleanup() {
            self.progress.set_status(RunStatus::AwaitingCleanupRetry);
            self.coordinator.emit(run, RunEventKind::CleanupFailed);
            return Err(RunError::Cleanup {
                error,
                recovery: self,
            });
        }

        self.coordinator
            .release(run.run_id())
            .map_err(|_| RunError::AdmissionUnavailable)?;
        let terminal_event = match &self.work {
            Ok(outcome) => RunEventKind::Finished(*outcome),
            Err(_) => RunEventKind::Failed,
        };
        self.coordinator.emit(run, terminal_event);
        self.work.map_err(RunError::Worker)
    }
}

impl<W: RunWorker> fmt::Debug for CleanupRecovery<'_, W> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CleanupRecovery")
            .field("run_id", &self.progress.run.run_id())
            .finish_non_exhaustive()
    }
}
