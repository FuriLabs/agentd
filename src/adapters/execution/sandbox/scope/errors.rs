use std::{fmt, io};

#[derive(Debug)]
pub enum ScopeError {
    Io(io::Error),
    MissingCgroup,
    LimitNotEnforced(&'static str),
    NotStarted,
    StatusTooLarge,
    InvalidStart,
    ExtraStatus,
    IncompleteStatus,
    InvalidStatus(serde_json::Error),
    StillActive,
    StopUnconfirmed,
    MissingPopulation,
}

impl From<io::Error> for ScopeError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl fmt::Display for ScopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::MissingCgroup => f.write_str("cgroup v2 is unavailable"),
            Self::LimitNotEnforced(file) => write!(f, "the scope did not enforce {file}"),
            Self::NotStarted => {
                f.write_str("the scope or Bubblewrap failed before starting the task")
            }
            Self::StatusTooLarge => f.write_str("Bubblewrap status exceeded its size limit"),
            Self::InvalidStart => f.write_str("invalid Bubblewrap start report"),
            Self::ExtraStatus => f.write_str("unexpected extra Bubblewrap status"),
            Self::IncompleteStatus => f.write_str("incomplete Bubblewrap status"),
            Self::InvalidStatus(error) => write!(f, "invalid Bubblewrap status: {error}"),
            Self::StillActive => f.write_str("the launcher or cgroup is still active"),
            Self::StopUnconfirmed => f.write_str("systemd did not confirm the scope stopped"),
            Self::MissingPopulation => f.write_str("the scope did not report cgroup population"),
        }
    }
}

impl std::error::Error for ScopeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::InvalidStatus(error) => Some(error),
            _ => None,
        }
    }
}
