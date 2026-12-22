use crate::engine::agent::turn::RecordedTurnError;

#[derive(Debug, thiserror::Error)]
pub enum ConversationError {
    #[error("sharing saved history and retained context requires approval")]
    SharingRequired,
    #[error("invalid context label, text or lifetime")]
    InvalidContext,
    #[error("persistent context requires a persistent session")]
    NeedsStorage,
    #[error("the latest exchange is not a text exchange")]
    UnsupportedHistory,
    #[error("the combined context exceeds 32 KiB")]
    TooLarge,
    #[error("session unavailable; reopen it before retrying")]
    Closed,
    #[error("{0}")]
    Turn(#[from] RecordedTurnError),
    #[error("run cancelled")]
    Cancelled,
    #[error("turn ended without a saved reply")]
    MissingReply,
}
