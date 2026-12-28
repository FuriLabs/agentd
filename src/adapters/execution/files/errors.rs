use crate::core::conversation::ToolOutcome;
use crate::engine::ports::tools::ToolExecution;
use std::io;

#[derive(Debug, thiserror::Error)]
pub(super) enum WorkspaceError {
    #[error("cannot open search directory")]
    SearchDirectory(#[source] io::Error),
    #[error("search cancelled")]
    Cancelled,
    #[error("use . or a relative directory without hidden, empty or dot components")]
    SearchPath,
    #[error(
        "use a nonempty single-line pattern of at most {} bytes",
        crate::configs::search::MAX_PATTERN_BYTES
    )]
    SearchPattern,
    #[error("use a relative glob without braces, hidden, empty or dot components")]
    InvalidGlob,
    #[error("use a limit from 1 to {}", crate::configs::search::MAX_LIMIT)]
    SearchLimit,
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

impl From<WorkspaceError> for ToolExecution {
    fn from(error: WorkspaceError) -> Self {
        use WorkspaceError::*;
        let message = error.to_string();
        match error {
            Published(_) => ToolOutcome::Uncertain(message).into(),
            // Only these diagnostics are designed for the client.
            SearchDirectory(_) | SearchPath | SearchPattern | InvalidGlob | SearchLimit
            | Cancelled => Self::client_failure(message),
            Io(_) | Unavailable | Arguments | InvalidPath | InvalidFile | InvalidText
            | TooLarge | NotUnique | Changed => ToolOutcome::Failed(message).into(),
        }
    }
}
