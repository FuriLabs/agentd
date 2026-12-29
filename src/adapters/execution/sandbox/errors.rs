//! Errors reported by execution adapters.

use super::{SandboxCleanup, ScopeError};

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    /// The executable path or wall-time limit is invalid.
    #[error("the sandbox task configuration is invalid")]
    InvalidTask,
    /// The sandbox or required controls could not be established.
    #[error("could not set up the sandbox: {0}")]
    Setup(#[source] ScopeError),
    /// The runner lost access to task output or status.
    #[error("could not monitor the sandbox: {0}")]
    Monitor(#[source] ScopeError),
    /// The runner could not confirm that the task tree stopped.
    #[error("could not confirm sandbox cleanup: {error}")]
    Cleanup {
        #[source]
        error: ScopeError,
        /// The original scope, available for cleanup retry.
        recovery: SandboxCleanup,
    },
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum DiscoveryError {
    #[error("access_denied")]
    AccessDenied,
    #[error("unavailable")]
    Unavailable,
    #[error("timeout")]
    Timeout,
}
