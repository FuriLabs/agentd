//! Transcript encoding and replay errors.

use crate::adapters::logging::TracedError;
use crate::engine::conversation::ConversationError;
use std::io;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("session storage failed: {0}")]
    Io(#[source] TracedError),
    #[error("expected a regular transcript with a single link")]
    InvalidFile,
    #[error("expected a sealed history descriptor")]
    InvalidSnapshot,
    #[error("session transcript is locked")]
    Busy,
    #[error("session transfer or memory storage exceeds 8 MiB")]
    TooLarge,
    #[error("import requires an empty session")]
    NotEmpty,
    #[error("{0}")]
    Transcript(#[from] TranscriptError),
    #[error("{0}")]
    Context(#[from] ConversationError),
}

impl StorageError {
    pub(super) fn lock(error: rustix::io::Errno) -> Self {
        if error == rustix::io::Errno::WOULDBLOCK {
            Self::Busy
        } else {
            Self::from(io::Error::from(error))
        }
    }
}

impl From<io::Error> for StorageError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.into())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TranscriptError {
    #[error("live progress cannot be saved as history")]
    LiveOnlyEvent,
    /// Conversation content is valid but not supported by this codec yet.
    #[error("unsupported conversation content")]
    UnsupportedConversationContent,
    /// Seeking or reading the transcript failed.
    #[error("read failed: {0}")]
    Read(#[source] TracedError),
    /// Writing an append failed and may have left a partial record.
    #[error("transcript write failed: {0}")]
    Write(#[source] TracedError),
    /// Syncing an append failed, so its durability is uncertain.
    #[error("could not confirm the write: {0}")]
    Sync(#[source] TracedError),
    #[error("a record exceeds the size limit")]
    RecordTooLong,
    /// The final record has no newline terminator.
    #[error("the last record is incomplete")]
    UnterminatedRecord,
    #[error("a record contains invalid JSON")]
    MalformedJson(#[source] serde_json::Error),
    #[error("could not encode a record")]
    Serialization(#[source] TracedError),
    /// The JSON record does not match the supported schema.
    #[error("a record has an invalid format")]
    InvalidRecord(#[source] serde_json::Error),
    #[error("unsupported history version {0}")]
    UnsupportedVersion(u64),
    #[error("a record belongs to a different session")]
    SessionMismatch,
    #[error("record {actual} is out of sequence after {previous}")]
    NonconsecutiveSequence {
        /// The last valid sequence, or zero for an empty prefix.
        previous: u64,
        actual: u64,
    },
}
