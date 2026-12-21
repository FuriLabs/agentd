//! Errors reported by execution adapters.

use std::{error::Error, fmt};

use super::{SandboxCleanup, ScopeError};

/// Failure to configure, run, or clean up the sandbox.
#[derive(Debug)]
pub enum SandboxError {
    /// The executable path or wall-time limit is invalid.
    InvalidTask,
    /// The sandbox or required controls could not be established.
    Setup(ScopeError),
    /// The runner lost access to task output or status.
    Monitor(ScopeError),
    /// The runner could not confirm that the task tree stopped.
    Cleanup {
        /// Why cleanup could not be confirmed.
        error: ScopeError,
        /// The original scope, available for cleanup retry.
        recovery: SandboxCleanup,
    },
}

impl fmt::Display for SandboxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTask => formatter.write_str("the sandbox task configuration is invalid"),
            Self::Setup(error) => write!(formatter, "could not set up the sandbox: {error}"),
            Self::Monitor(error) => write!(formatter, "could not monitor the sandbox: {error}"),
            Self::Cleanup { error, .. } => {
                write!(formatter, "could not confirm sandbox cleanup: {error}")
            }
        }
    }
}

impl Error for SandboxError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidTask => None,
            Self::Setup(error) | Self::Monitor(error) | Self::Cleanup { error, .. } => Some(error),
        }
    }
}
