use crate::core::history::HistoryRecord;

pub trait Journal: Send {
    fn persistent(&self) -> bool;
    fn validate(&self, _record: &HistoryRecord) -> Result<(), HistoryWriteError> {
        Ok(())
    }
    /// Acknowledge a persistent record only after it is durable.
    fn append(
        &mut self,
        record: &HistoryRecord,
    ) -> impl Future<Output = Result<(), HistoryWriteError>> + Send;
}
mod errors;
pub use errors::HistoryWriteError;
