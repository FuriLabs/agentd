use crate::core::history::HistoryEntry;
use crate::core::history::HistoryRecord;

pub trait Journal: Send {
    fn persistent(&self) -> bool;
    fn append(&mut self, record: &HistoryRecord) -> Result<(), HistoryWriteError>;
}
mod errors;
pub use errors::HistoryWriteError;

/// Appends required records to one session's history.
pub trait HistoryWriter {
    /// Acknowledges an append only after the record is durable.
    fn append(&mut self, entry: HistoryEntry) -> Result<(), HistoryWriteError>;
}
