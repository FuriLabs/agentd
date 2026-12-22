use crate::core::history::HistoryRecord;

pub trait Journal: Send {
    fn persistent(&self) -> bool;
    /// Acknowledge a persistent record only after it is durable.
    fn append(&mut self, record: &HistoryRecord) -> Result<(), HistoryWriteError>;
}
mod errors;
pub use errors::HistoryWriteError;
