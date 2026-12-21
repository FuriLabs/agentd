use std::{fmt, io};

#[derive(Debug)]
pub(super) enum WorkspaceError {
    Unavailable,
    Arguments,
    InvalidPath,
    InvalidFile,
    InvalidText,
    TooLarge,
    NotUnique,
    Changed,
    Io(io::Error),
}

impl From<io::Error> for WorkspaceError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rustix::io::Errno> for WorkspaceError {
    fn from(error: rustix::io::Errno) -> Self {
        Self::Io(error.into())
    }
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "tool unavailable for this workspace",
            Self::Arguments => "invalid tool arguments",
            Self::InvalidPath => "expected a relative workspace path",
            Self::InvalidFile => "expected a regular file with a single link",
            Self::InvalidText => "expected UTF-8 text without NUL bytes",
            Self::TooLarge => "file operation exceeds size limit",
            Self::NotUnique => "old text must match exactly once",
            Self::Changed => "file changed during edit",
            Self::Io(error) => return error.fmt(f),
        })
    }
}

impl std::error::Error for WorkspaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}
