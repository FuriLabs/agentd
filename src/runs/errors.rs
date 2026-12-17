//! Run admission and lifecycle errors.

use super::{ActiveRun, RunId};

impl std::fmt::Display for AdmissionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::SessionBusy { .. } => "another run is using this session",
            Self::CapacityReached { .. } => "all run slots are in use",
            Self::RunIdInUse => "another run already has this ID",
        })
    }
}

/// The reason a run was not admitted.
#[derive(Debug, PartialEq, Eq)]
pub enum AdmissionError {
    /// The requested session already has an active run.
    SessionBusy {
        /// The run holding the session.
        run_id: RunId,
    },
    /// Every run slot is in use.
    CapacityReached {
        /// An unordered snapshot of the runs occupying slots.
        active_runs: Vec<ActiveRun>,
    },
    /// The supplied run ID already identifies an active run.
    RunIdInUse,
}

/// A failure during run admission, work, or cleanup.
#[derive(Debug)]
pub enum RunError<E, Recovery> {
    /// Admission rejected the run before work started.
    Admission(AdmissionError),
    /// Work failed and the reservation was released after cleanup.
    Worker(E),
    /// Cleanup failed, so the session and run slot remain reserved.
    Cleanup {
        /// The cleanup failure.
        error: E,
        /// The original work result and the means to retry cleanup.
        recovery: Recovery,
    },
    /// The admission lock was poisoned.
    AdmissionUnavailable,
}

/// The admission lock was poisoned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdmissionUnavailable;
