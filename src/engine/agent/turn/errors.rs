//! Failures from the turn workflows.

use crate::engine::ports::history::HistoryWriteError;
use crate::engine::ports::provider::{ConnectionError, ProviderError};
use crate::engine::runs::{AdmissionError, AdmissionUnavailable};
use std::fmt;

/// A text turn that could not complete or save its required history.
#[derive(Debug, thiserror::Error)]
pub enum RecordedTurnError {
    #[error("{0}")]
    Admission(#[source] AdmissionError),
    #[error("{}", AdmissionUnavailable)]
    AdmissionUnavailable,
    /// The provider could not be configured for this run.
    #[error("{0}")]
    Connection(#[from] ConnectionError),
    #[error("{0}")]
    Provider(#[source] ProviderError),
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
}

/// The history entry the workflow was trying to save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryStage {
    Summary,
    /// The run's admission record.
    Admission,
    /// The user's prompt.
    Prompt,
    /// A stop request observed before the next provider or tool action.
    Cancellation,
    /// The assistant reply containing the tool request.
    ToolRequest,
    /// The outcome returned by the tool.
    ToolResult,
    /// The provider's reply.
    Reply,
    /// The final run outcome.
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

#[derive(Debug, thiserror::Error)]
pub enum TurnError<E> {
    /// The provider failed or requested an unavailable tool.
    #[error("{0}")]
    Provider(#[from] ProviderError),
    #[error("could not record message: {0}")]
    Record(#[source] E),
}
