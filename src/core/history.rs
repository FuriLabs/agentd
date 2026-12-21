use super::conversation::Message;
use super::runs::{RunEvent, RunId, SessionId};
use std::num::NonZeroU64;
/// Conversation content or a run lifecycle event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryEntry {
    /// Summary of preceding exchanges, with a count of recent pairs to replay verbatim.
    Summary {
        session_id: SessionId,
        run_id: RunId,
        text: String,
        keep: usize,
    },
    /// A lifecycle event for a run.
    Lifecycle(RunEvent),
    /// A message from a run's conversation.
    Conversation {
        /// The session whose history contains the message.
        session_id: SessionId,
        /// The run that produced the message.
        run_id: RunId,
        /// The recorded message.
        message: Message,
    },
}

impl HistoryEntry {
    /// Returns the session that owns the entry.
    pub fn session_id(&self) -> SessionId {
        match self {
            Self::Lifecycle(event) => event.session_id(),
            Self::Conversation { session_id, .. } | Self::Summary { session_id, .. } => *session_id,
        }
    }
}

/// An entry with its session-history sequence and timestamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRecord {
    sequence: NonZeroU64,
    timestamp_ms: u64,
    entry: HistoryEntry,
    pub(crate) context: Vec<(String, String)>,
}

impl HistoryRecord {
    /// Associates a history entry with its sequence and timestamp.
    pub fn new(sequence: NonZeroU64, timestamp_ms: u64, entry: HistoryEntry) -> Self {
        Self {
            sequence,
            timestamp_ms,
            entry,
            context: Vec::new(),
        }
    }

    /// Returns the record's position in session history.
    pub fn sequence(&self) -> NonZeroU64 {
        self.sequence
    }

    /// Returns the timestamp in Unix milliseconds.
    pub fn timestamp_ms(&self) -> u64 {
        self.timestamp_ms
    }

    /// Borrows the recorded entry.
    pub fn entry(&self) -> &HistoryEntry {
        &self.entry
    }

    /// Takes ownership of the recorded entry.
    pub fn into_entry(self) -> HistoryEntry {
        self.entry
    }
}
