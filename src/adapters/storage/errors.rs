//! Transcript encoding and replay errors.

use crate::adapters::logging::TracedError;
use crate::engine::conversation::ConversationError;
use std::{fmt, io};

#[derive(Debug)]
pub enum StorageError {
    Io(TracedError),
    InvalidFile,
    Busy,
    TooLarge,
    NotEmpty,
    Transcript(TranscriptError),
    Context(ConversationError),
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
impl From<TranscriptError> for StorageError {
    fn from(error: TranscriptError) -> Self {
        Self::Transcript(error)
    }
}
impl From<ConversationError> for StorageError {
    fn from(error: ConversationError) -> Self {
        Self::Context(error)
    }
}
impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "session storage failed: {error}"),
            Self::InvalidFile => f.write_str("expected a regular transcript with a single link"),
            Self::Busy => f.write_str("session transcript is locked"),
            Self::TooLarge => f.write_str("session transfer or memory storage exceeds 8 MiB"),
            Self::NotEmpty => f.write_str("import requires an empty session"),
            Self::Transcript(error) => error.fmt(f),
            Self::Context(error) => error.fmt(f),
        }
    }
}
impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Transcript(error) => Some(error),
            Self::Context(error) => Some(error),
            _ => None,
        }
    }
}

/// Why a transcript operation failed.
#[derive(Debug)]
pub enum TranscriptError {
    /// The event is live-only.
    LiveOnlyEvent,
    /// Conversation content is valid but not supported by this codec yet.
    UnsupportedConversationContent,
    /// Seeking or reading the transcript failed.
    Read(TracedError),
    /// Writing an append failed and may have left a partial record.
    Write(TracedError),
    /// Syncing an append failed, so its durability is uncertain.
    Sync(TracedError),
    /// The record exceeds the supplied size limit.
    RecordTooLong,
    /// The final record has no newline terminator.
    UnterminatedRecord,
    /// The complete record is not valid JSON.
    MalformedJson(serde_json::Error),
    /// The record could not be serialized.
    Serialization(TracedError),
    /// The JSON record does not match the supported schema.
    InvalidRecord(serde_json::Error),
    /// The record uses an unsupported schema version.
    UnsupportedVersion(u64),
    /// The record belongs to a different session.
    SessionMismatch,
    /// The record's sequence does not follow the valid prefix.
    NonconsecutiveSequence {
        /// The last valid sequence, or zero for an empty prefix.
        previous: u64,
        /// The sequence found in the record.
        actual: u64,
    },
}

impl fmt::Display for TranscriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LiveOnlyEvent => f.write_str("live progress cannot be saved as history"),
            Self::UnsupportedConversationContent => f.write_str("unsupported conversation content"),
            Self::Read(error) => write!(f, "read failed: {error}"),
            Self::Write(error) => write!(f, "transcript write failed: {error}"),
            Self::Sync(error) => write!(f, "could not confirm the write: {error}"),
            Self::RecordTooLong => f.write_str("a record exceeds the size limit"),
            Self::UnterminatedRecord => f.write_str("the last record is incomplete"),
            Self::MalformedJson(_) => f.write_str("a record contains invalid JSON"),
            Self::Serialization(_) => f.write_str("could not encode a record"),
            Self::InvalidRecord(_) => f.write_str("a record has an invalid format"),
            Self::UnsupportedVersion(version) => write!(f, "unsupported history version {version}"),
            Self::SessionMismatch => f.write_str("a record belongs to a different session"),
            Self::NonconsecutiveSequence { previous, actual } => {
                write!(f, "record {actual} is out of sequence after {previous}")
            }
        }
    }
}

impl std::error::Error for TranscriptError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(error)
            | Self::Write(error)
            | Self::Sync(error)
            | Self::Serialization(error) => Some(error),
            Self::MalformedJson(error) | Self::InvalidRecord(error) => Some(error),
            _ => None,
        }
    }
}
