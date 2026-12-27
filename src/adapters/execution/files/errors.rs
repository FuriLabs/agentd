use std::io;

#[derive(Debug, thiserror::Error)]
pub(super) enum WorkspaceError {
    #[error("file published but directory sync failed: {0}")]
    Published(#[source] io::Error),
    #[error("tool unavailable for this workspace")]
    Unavailable,
    #[error("invalid tool arguments")]
    Arguments,
    #[error("expected a relative workspace path")]
    InvalidPath,
    #[error("expected a regular file with a single link")]
    InvalidFile,
    #[error("expected UTF-8 text without NUL bytes")]
    InvalidText,
    #[error("file operation exceeds size limit")]
    TooLarge,
    #[error("old text must match exactly once")]
    NotUnique,
    #[error("file changed during edit")]
    Changed,
    #[error("{0}")]
    Io(#[from] io::Error),
}

impl From<rustix::io::Errno> for WorkspaceError {
    fn from(error: rustix::io::Errno) -> Self {
        Self::Io(error.into())
    }
}
