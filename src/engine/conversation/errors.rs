use crate::engine::ports::history::HistoryWriteError;
use crate::engine::ports::provider::{ConnectionError, ProviderError};
use crate::engine::runs::{AdmissionError, AdmissionUnavailable};
use std::fmt;

#[derive(Debug, thiserror::Error)]
pub enum ConversationError {
    #[error("no tool call IDs remaining")]
    CallIdExhausted,
    #[error("tool authorization failed: {0}")]
    Authorization(#[from] crate::engine::ports::tools::AuthorizationError),
    #[error("record cannot be encoded: {0}")]
    RecordRejected(#[source] HistoryWriteError),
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
    Admission(#[from] AdmissionError),
    #[error("{0}")]
    AdmissionUnavailable(#[from] AdmissionUnavailable),
    #[error("{0}")]
    Connection(#[from] ConnectionError),
    #[error("{0}")]
    Provider(#[from] ProviderError),
    #[error("could not confirm saving {stage}: {error}")]
    History {
        stage: HistoryStage,
        #[source]
        error: HistoryWriteError,
    },
    #[error("{provider_error}; could not confirm saving {stage}: {error}")]
    ProviderAndHistory {
        provider_error: ProviderError,
        stage: HistoryStage,
        #[source]
        error: HistoryWriteError,
    },
    #[error("run cancelled")]
    Cancelled,
    #[error("agent worker stopped")]
    Worker(#[from] tokio::task::JoinError),
    #[error("turn ended without a saved reply")]
    MissingReply,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryStage {
    Summary,
    Admission,
    Prompt,
    Cancellation,
    ToolRequest,
    ToolResult,
    Reply,
    FinalOutcome,
}

impl fmt::Display for HistoryStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Summary => "the conversation summary",
            Self::Admission => "the start of the turn",
            Self::Prompt => "the prompt",
            Self::Cancellation => "the cancellation request",
            Self::ToolRequest => "the tool request",
            Self::ToolResult => "the tool result",
            Self::Reply => "the reply",
            Self::FinalOutcome => "the final turn outcome",
        })
    }
}
