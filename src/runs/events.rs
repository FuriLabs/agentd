//! Typed run lifecycle events.

use super::{RunId, RunOutcome, SessionId};

/// A lifecycle event associated with a run and its session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunEvent {
    run_id: RunId,
    session_id: SessionId,
    kind: RunEventKind,
}

impl RunEvent {
    /// Associates a lifecycle event with its run and session.
    pub fn new(run_id: RunId, session_id: SessionId, kind: RunEventKind) -> Self {
        Self {
            run_id,
            session_id,
            kind,
        }
    }

    /// Returns the run that produced the event.
    pub fn run_id(&self) -> RunId {
        self.run_id
    }

    /// Returns the session associated with the run.
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// Returns what happened in the run.
    pub fn kind(&self) -> RunEventKind {
        self.kind
    }
}

/// What happened during a run, separate from conversation content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunEventKind {
    /// The run acquired a session reservation and a slot.
    Admitted,
    /// The coordinator accepted a request to stop the run.
    CancellationRequested,
    /// A cleanup attempt began.
    CleanupStarted,
    /// Cleanup failed and the reservation remains held.
    CleanupFailed,
    /// The run completed or stopped cooperatively and released its reservation.
    Finished(RunOutcome),
    /// Work failed and the run released its reservation after cleanup.
    Failed,
}
