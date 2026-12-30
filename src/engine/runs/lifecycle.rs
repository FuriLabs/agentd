//! Coordinates admission, work, and cleanup for an individual run.

use std::{
    fmt,
    num::NonZeroUsize,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use tokio_util::sync::CancellationToken;

use super::{
    ActiveRun, AdmissionError, AdmissionUnavailable, DEFAULT_MAX_ACTIVE_RUNS, RunAdmission,
    RunError, RunEvent, RunEventKind, RunId, RunOutcome, RunStatus, SessionId,
};

/// The result of running a worker or retrying its cleanup.
pub type RunResult<'a, W> =
    Result<RunOutcome, RunError<<W as RunWorker>::Error, CleanupRecovery<'a, W>>>;

/// A worker's read-only view of its cancellation request.
pub struct RunCancellation<'a>(&'a RunProgress);

impl RunCancellation<'_> {
    // Claim the final journal writes before acknowledging success to the client.
    pub(crate) fn begin_finalization(&self) -> bool {
        let mut phase = self.0.lock_phase();
        if *phase != RunStatus::Working {
            return false;
        }
        *phase = RunStatus::CleaningUp;
        true
    }

    pub(crate) fn worker_token(&self) -> CancellationToken {
        self.0.cancel.child_token()
    }

    /// Returns whether the coordinator has requested cancellation.
    pub fn is_requested(&self) -> bool {
        self.0.cancel.is_cancelled()
    }

    /// Drop pending provider I/O on cancellation, never a journal write or tool action.
    pub(crate) async fn until_cancelled<T>(&self, request: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            _ = self.0.cancel.cancelled() => None,
            result = request => (!self.is_requested()).then_some(result),
        }
    }
}

pub(super) struct RunProgress {
    run: ActiveRun,
    cancel: CancellationToken,
    phase: Mutex<RunStatus>,
}

enum CancellationRequest {
    Accepted,
    AlreadyRequested,
    Unavailable,
}

impl RunProgress {
    pub(super) fn new(run: ActiveRun) -> Self {
        Self {
            run,
            cancel: CancellationToken::new(),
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
                self.cancel.cancel();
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
    admission: Mutex<RunAdmission>,
    event_sink: Option<Box<dyn Fn(RunEvent) + Send + Sync>>,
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
            admission: Mutex::new(RunAdmission::new(max_active_runs)),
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
        let progress = self.lock_admission()?.progress(run_id);
        Ok(progress.map(|progress| progress.status()))
    }

    /// Lists runs with observable phases in no particular order.
    pub fn live_runs(&self) -> Result<Vec<LiveRun>, AdmissionUnavailable> {
        let runs = self
            .lock_admission()?
            .live_progress()
            .map(|progress| LiveRun {
                run: progress.run,
                status: progress.status(),
            })
            .collect();
        Ok(runs)
    }

    /// Requests cancellation and reports whether the run was still accepting requests.
    pub fn request_cancel(&self, run_id: RunId) -> Result<bool, AdmissionUnavailable> {
        let progress = self.lock_admission()?.progress(run_id);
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

    /// Hold a reservation through the final write when no fallible cleanup is needed.
    pub(crate) async fn run_scoped<E>(
        &self,
        session_id: SessionId,
        run_id: RunId,
        work: impl AsyncFnOnce(&RunCancellation<'_>) -> Result<RunOutcome, E>,
    ) -> Result<RunOutcome, E>
    where
        E: From<AdmissionError> + From<AdmissionUnavailable>,
    {
        let progress = self.lock_admission()?.admit(session_id, run_id)?;
        // A dropped future or panic skips finish. Only scoped work has no cleanup to retry.
        let reservation = ReservationGuard {
            admission: &self.admission,
            run_id: Some(run_id),
        };
        self.emit(progress.run, RunEventKind::Admitted);
        let result = work(&RunCancellation(&progress)).await;
        self.begin_cleanup(&progress);
        reservation.dismiss();
        self.finish(progress.run, &result)?;
        result
    }

    /// Admits a run and executes work and cleanup on the calling thread.
    pub fn run<'a, W: RunWorker>(
        &'a self,
        session_id: SessionId,
        run_id: RunId,
        worker: &'a mut W,
    ) -> RunResult<'a, W> {
        let progress = self.lock_admission()?.admit(session_id, run_id)?;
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

    fn begin_cleanup(&self, progress: &RunProgress) {
        progress.set_status(RunStatus::CleaningUp);
        self.emit(progress.run, RunEventKind::CleanupStarted);
    }

    fn emit(&self, run: ActiveRun, kind: RunEventKind) {
        if let Some(sink) = &self.event_sink {
            sink(RunEvent::new(run.run_id(), run.session_id(), kind));
        }
    }

    fn finish<E>(
        &self,
        run: ActiveRun,
        result: &Result<RunOutcome, E>,
    ) -> Result<(), AdmissionUnavailable> {
        let released = self.lock_admission()?.release(run.run_id());
        debug_assert!(released, "the coordinator still owns the admitted run");
        let event = match result {
            Ok(outcome) => RunEventKind::Finished(*outcome),
            Err(_) => RunEventKind::Failed,
        };
        self.emit(run, event);
        Ok(())
    }

    fn lock_admission(&self) -> Result<MutexGuard<'_, RunAdmission>, AdmissionUnavailable> {
        self.admission.lock().map_err(|_| AdmissionUnavailable)
    }
}

impl Default for RunCoordinator {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ACTIVE_RUNS)
    }
}

struct ReservationGuard<'a> {
    admission: &'a Mutex<RunAdmission>,
    run_id: Option<RunId>,
}

impl ReservationGuard<'_> {
    fn dismiss(mut self) {
        self.run_id = None;
    }
}

impl Drop for ReservationGuard<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.run_id {
            self.admission
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .release(id);
        }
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
        self.coordinator.begin_cleanup(&self.progress);
        if let Err(error) = self.worker.cleanup() {
            self.progress.set_status(RunStatus::AwaitingCleanupRetry);
            self.coordinator.emit(run, RunEventKind::CleanupFailed);
            return Err(RunError::Cleanup {
                error,
                recovery: self,
            });
        }

        self.coordinator.finish(run, &self.work)?;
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
