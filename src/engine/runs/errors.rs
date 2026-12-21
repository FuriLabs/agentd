//! Run admission and lifecycle errors.

use super::{ActiveRun, RunId};
use std::fmt;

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

impl fmt::Display for AdmissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SessionBusy { .. } => "another run is using this session",
            Self::CapacityReached { .. } => "all run slots are in use",
            Self::RunIdInUse => "another run already has this ID",
        })
    }
}

impl std::error::Error for AdmissionError {}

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

impl fmt::Display for AdmissionUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("could not check for active runs")
    }
}

impl std::error::Error for AdmissionUnavailable {}

impl<E: fmt::Display, R> fmt::Display for RunError<E, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Admission(error) => error.fmt(f),
            Self::Worker(error) => error.fmt(f),
            Self::Cleanup { error, .. } => write!(f, "run cleanup failed: {error}"),
            Self::AdmissionUnavailable => AdmissionUnavailable.fmt(f),
        }
    }
}

impl<E: std::error::Error + 'static, R: fmt::Debug> std::error::Error for RunError<E, R> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Admission(error) => Some(error),
            Self::Worker(error) | Self::Cleanup { error, .. } => Some(error),
            Self::AdmissionUnavailable => None,
        }
    }
}
