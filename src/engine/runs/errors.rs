//! Run admission and lifecycle errors.

use super::{ActiveRun, RunId};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AdmissionError {
    #[error("another run is using this session")]
    SessionBusy { run_id: RunId },
    #[error("all run slots are in use")]
    CapacityReached {
        /// An unordered snapshot of the runs occupying slots.
        active_runs: Vec<ActiveRun>,
    },
    #[error("another run already has this ID")]
    RunIdInUse,
}

#[derive(Debug, thiserror::Error)]
pub enum RunError<E, Recovery> {
    #[error("{0}")]
    Admission(#[from] AdmissionError),
    /// Work failed and the reservation was released after cleanup.
    #[error("{0}")]
    Worker(#[source] E),
    /// Cleanup failed, so the session and run slot remain reserved.
    #[error("run cleanup failed: {error}")]
    Cleanup {
        #[source]
        error: E,
        /// The original work result and the means to retry cleanup.
        recovery: Recovery,
    },
    /// The admission lock was poisoned.
    #[error("{}", AdmissionUnavailable)]
    AdmissionUnavailable,
}

/// The admission lock was poisoned.
#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
#[error("could not check for active runs")]
pub struct AdmissionUnavailable;

impl<E, Recovery> From<AdmissionUnavailable> for RunError<E, Recovery> {
    fn from(_: AdmissionUnavailable) -> Self {
        Self::AdmissionUnavailable
    }
}
