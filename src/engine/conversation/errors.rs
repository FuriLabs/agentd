use crate::engine::agent::turn::RecordedTurnError;
use std::fmt;

#[derive(Debug)]
pub enum ConversationError {
    SharingRequired,
    InvalidContext,
    NeedsStorage,
    UnsupportedHistory,
    TooLarge,
    Closed,
    Turn(RecordedTurnError),
    Cancelled,
    MissingReply,
}

impl From<RecordedTurnError> for ConversationError {
    fn from(error: RecordedTurnError) -> Self {
        Self::Turn(error)
    }
}

impl fmt::Display for ConversationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SharingRequired => {
                f.write_str("sharing saved history and retained context requires approval")
            }
            Self::InvalidContext => f.write_str("invalid context label, text or lifetime"),
            Self::NeedsStorage => f.write_str("persistent context requires a persistent session"),
            Self::UnsupportedHistory => f.write_str("the latest exchange is not a text exchange"),
            Self::TooLarge => f.write_str("the combined context exceeds 32 KiB"),
            Self::Closed => f.write_str("session unavailable; reopen it before retrying"),
            Self::Turn(error) => error.fmt(f),
            Self::Cancelled => f.write_str("run cancelled"),
            Self::MissingReply => f.write_str("turn ended without a saved reply"),
        }
    }
}

impl std::error::Error for ConversationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Turn(error) => Some(error),
            _ => None,
        }
    }
}
