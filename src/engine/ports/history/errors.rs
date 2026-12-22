/// Why a required history append was not acknowledged.
#[derive(Debug, thiserror::Error)]
pub enum HistoryWriteError {
    #[error("history is unavailable")]
    Unavailable,
    #[error("history cannot store this type of entry")]
    UnsupportedEntry,
    /// Some or all of the record may have been written without a durable acknowledgement.
    #[error("the write may be incomplete")]
    DurabilityUnknown,
    #[error("history cannot store this type of entry")]
    Encoding(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("the write may be incomplete")]
    Write(#[source] Box<dyn std::error::Error + Send + Sync>),
}
