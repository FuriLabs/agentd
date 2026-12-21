//! Run lifecycle, ownership, events, and shutdown.

use std::{
    collections::HashMap,
    num::NonZeroUsize,
    sync::{Arc, Weak},
};

mod errors;
mod lifecycle;

pub use errors::{AdmissionError, AdmissionUnavailable, RunError};

pub use crate::core::runs::{RunEvent, RunEventKind, RunId, RunOutcome, RunStatus, SessionId};
use lifecycle::RunProgress;
pub use lifecycle::{RunCancellation, RunCoordinator, RunWorker};

use crate::configs::runs::DEFAULT_MAX_ACTIVE_RUNS;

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
struct RunAdmission {
    max_active_runs: NonZeroUsize,
    // Losing the cleanup handle ends live status, not the reservation.
    reservations: HashMap<RunId, (SessionId, Weak<RunProgress>)>,
}

impl RunAdmission {
    /// Creates an empty admission tracker with the given run limit.
    fn new(max_active_runs: NonZeroUsize) -> Self {
        Self {
            max_active_runs,
            reservations: HashMap::new(),
        }
    }

    /// Reserves the session and a run slot or rejects the request immediately.
    fn admit(
        &mut self,
        session_id: SessionId,
        run_id: RunId,
    ) -> Result<Arc<RunProgress>, AdmissionError> {
        for (&active_run, (active_session, _)) in &self.reservations {
            if *active_session == session_id {
                return Err(AdmissionError::SessionBusy { run_id: active_run });
            }
        }
        if self.reservations.contains_key(&run_id) {
            return Err(AdmissionError::RunIdInUse);
        }
        if self.reservations.len() >= self.max_active_runs.get() {
            let active_runs = self
                .reservations
                .iter()
                .map(|(&run_id, &(session_id, _))| ActiveRun { run_id, session_id })
                .collect();
            return Err(AdmissionError::CapacityReached { active_runs });
        }

        let progress = Arc::new(RunProgress::new(ActiveRun { run_id, session_id }));
        self.reservations
            .insert(run_id, (session_id, Arc::downgrade(&progress)));
        Ok(progress)
    }

    /// Releases an active reservation after cleanup and reports whether it existed.
    fn release(&mut self, run_id: RunId) -> bool {
        self.reservations.remove(&run_id).is_some()
    }

    fn progress(&self, run_id: RunId) -> Option<Arc<RunProgress>> {
        let (_, progress) = self.reservations.get(&run_id)?;
        progress.upgrade()
    }

    fn live_progress(&self) -> impl Iterator<Item = Arc<RunProgress>> + '_ {
        self.reservations
            .values()
            .filter_map(|(_, progress)| progress.upgrade())
    }
}

impl Default for RunAdmission {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ACTIVE_RUNS)
    }
}

#[cfg(test)]
mod tests;
