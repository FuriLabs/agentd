//! Run and session identity, status, and outcomes.

mod errors;
pub use errors::InvalidSessionId;

/// Identifies a session independently of its name or location.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionId(u128);

impl std::str::FromStr for SessionId {
    type Err = InvalidSessionId;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        // u128 accepts a leading '+', but the session protocol allows digits only.
        if value.starts_with('+') {
            return Err(InvalidSessionId);
        }
        value.parse().map(Self).map_err(|_| InvalidSessionId)
    }
}

#[cfg(test)]
mod tests;

impl SessionId {
    /// Wraps a unique value already assigned to a session.
    pub fn new(value: u128) -> Self {
        Self(value)
    }

    /// Returns the ID's numeric value.
    pub fn as_u128(self) -> u128 {
        self.0
    }
}

/// The identity for an individual run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RunId(u128);

impl RunId {
    /// Wraps a caller-assigned value that must not be reused.
    pub fn new(value: u128) -> Self {
        Self(value)
    }

    /// Returns the ID's numeric value.
    pub fn as_u128(self) -> u128 {
        self.0
    }
}

/// The live phase of an admitted run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    /// The worker is doing work.
    Working,
    /// The worker has been asked to stop.
    CancellationRequested,
    /// The worker is cleaning up.
    CleaningUp,
    /// Cleanup failed and can be retried.
    AwaitingCleanupRetry,
}

/// The outcome of work that completed or stopped cooperatively.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    /// Work completed.
    Completed,
    /// The worker stopped in response to cancellation.
    Cancelled,
}

mod events;
pub use events::{RunEvent, RunEventKind};
