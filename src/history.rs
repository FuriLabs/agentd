//! Shared types for ordered session history.

use std::num::NonZeroU64;

use crate::conversation::Message;
use crate::runs::{RunEvent, RunId, SessionId};

pub use super::errors::HistoryWriteError;

/// Appends required records to one session's history.
pub trait HistoryWriter {
    /// Acknowledges an append only after the record is durable.
    fn append(&mut self, timestamp_ms: u64, entry: HistoryEntry) -> Result<(), HistoryWriteError>;
}

/// Conversation content or a run lifecycle event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryEntry {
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
            Self::Conversation { session_id, .. } => *session_id,
        }
    }
}

/// An entry with its session-history sequence and timestamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRecord {
    sequence: NonZeroU64,
    timestamp_ms: u64,
    entry: HistoryEntry,
}

impl HistoryRecord {
    /// Associates a history entry with its sequence and timestamp.
    pub fn new(sequence: NonZeroU64, timestamp_ms: u64, entry: HistoryEntry) -> Self {
        Self {
            sequence,
            timestamp_ms,
            entry,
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
