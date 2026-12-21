use std::fmt;

/// Why a required history append was not acknowledged.
#[derive(Debug)]
pub enum HistoryWriteError {
    /// The history writer is unavailable.
    Unavailable,
    /// The history writer cannot record this kind of entry.
    UnsupportedEntry,
    /// Some or all of the record may have been written without a durable acknowledgement.
    DurabilityUnknown,
    Encoding(Box<dyn std::error::Error + Send + Sync>),
    Write(Box<dyn std::error::Error + Send + Sync>),
}

impl fmt::Display for HistoryWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "history is unavailable",
            Self::UnsupportedEntry | Self::Encoding(_) => "history cannot store this type of entry",
            Self::DurabilityUnknown | Self::Write(_) => "the write may be incomplete",
        })
    }
}

impl std::error::Error for HistoryWriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Encoding(error) | Self::Write(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}
