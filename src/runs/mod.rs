//! Run lifecycle, ownership, events, and shutdown.

use std::{collections::HashMap, num::NonZeroUsize};

mod errors;
mod events;
mod lifecycle;
mod types;

pub use errors::{AdmissionError, AdmissionUnavailable, RunError};
pub use events::{RunEvent, RunEventKind};
pub use lifecycle::{
    CleanupRecovery, LiveRun, RunCancellation, RunCoordinator, RunResult, RunWorker,
};
pub use types::{RunId, RunOutcome, RunStatus, SessionId};

const DEFAULT_MAX_ACTIVE_RUNS: NonZeroUsize = NonZeroUsize::new(2).unwrap();

/// Identifies a run and its session in an admission report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveRun {
    run_id: RunId,
    session_id: SessionId,
}

impl ActiveRun {
    /// Returns the run occupying a slot.
    pub fn run_id(&self) -> RunId {
        self.run_id
    }

    /// Returns the session held by the run.
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }
}

/// Tracks run slots and session reservations within one process.
pub struct RunAdmission {
    max_active_runs: NonZeroUsize,
    sessions_by_run: HashMap<RunId, SessionId>,
}

impl RunAdmission {
    /// Creates an empty admission tracker with the given run limit.
    pub fn new(max_active_runs: NonZeroUsize) -> Self {
        Self {
            max_active_runs,
            sessions_by_run: HashMap::new(),
        }
    }

    /// Reserves the session and a run slot or rejects the request immediately.
    pub fn admit(&mut self, session_id: SessionId, run_id: RunId) -> Result<(), AdmissionError> {
        for (&active_run, &active_session) in &self.sessions_by_run {
            if active_session == session_id {
                return Err(AdmissionError::SessionBusy { run_id: active_run });
            }
        }
        if self.sessions_by_run.contains_key(&run_id) {
            return Err(AdmissionError::RunIdInUse);
        }
        if self.sessions_by_run.len() >= self.max_active_runs.get() {
            let active_runs = self.active_runs().collect();
            return Err(AdmissionError::CapacityReached { active_runs });
        }

        self.sessions_by_run.insert(run_id, session_id);
        Ok(())
    }

    /// Releases an active reservation after cleanup and reports whether it existed.
    pub fn release(&mut self, run_id: RunId) -> bool {
        self.sessions_by_run.remove(&run_id).is_some()
    }

    fn active_runs(&self) -> impl Iterator<Item = ActiveRun> + '_ {
        self.sessions_by_run
            .iter()
            .map(|(&run_id, &session_id)| ActiveRun { run_id, session_id })
    }
}

impl Default for RunAdmission {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ACTIVE_RUNS)
    }
}

#[cfg(test)]
mod tests;
