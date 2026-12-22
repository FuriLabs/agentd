use std::io;

#[derive(Debug, thiserror::Error)]
pub enum ScopeError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("cgroup v2 is unavailable")]
    MissingCgroup,
    #[error("the scope did not enforce {0}")]
    LimitNotEnforced(&'static str),
    #[error("the scope or Bubblewrap failed before starting the task")]
    NotStarted,
    #[error("Bubblewrap status exceeded its size limit")]
    StatusTooLarge,
    #[error("invalid Bubblewrap start report")]
    InvalidStart,
    #[error("unexpected extra Bubblewrap status")]
    ExtraStatus,
    #[error("incomplete Bubblewrap status")]
    IncompleteStatus,
    #[error("invalid Bubblewrap status: {0}")]
    InvalidStatus(#[source] serde_json::Error),
    #[error("the launcher or cgroup is still active")]
    StillActive,
    #[error("systemd did not confirm the scope stopped")]
    StopUnconfirmed,
    #[error("the scope did not report cgroup population")]
    MissingPopulation,
}
