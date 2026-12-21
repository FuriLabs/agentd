//! Failures from the turn workflows.

use crate::engine::ports::history::HistoryWriteError;
use crate::engine::ports::provider::{ConnectionError, ProviderError};
use crate::engine::runs::{AdmissionError, AdmissionUnavailable};
use std::fmt;

/// A text turn that could not complete or save its required history.
#[derive(Debug)]
pub enum RecordedTurnError {
    /// The run was rejected before starting.
    Admission(AdmissionError),
    /// The run coordinator could not access its admission state.
    AdmissionUnavailable,
    /// The provider could not be configured for this run.
    Connection(ConnectionError),
    /// The provider failed to produce a reply.
    Provider(ProviderError),
    /// A required record was not acknowledged.
    History {
        /// Identifies the required record.
        stage: HistoryStage,
        /// Explains why the write was not acknowledged.
        error: HistoryWriteError,
    },
    /// The provider failed and saving its outcome also failed.
    ProviderAndHistory {
        /// The original provider failure.
        provider_error: ProviderError,
        /// Identifies the required record.
        stage: HistoryStage,
        /// Explains why the write was not acknowledged.
        error: HistoryWriteError,
    },
}

impl fmt::Display for RecordedTurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Admission(error) => error.fmt(f),
            Self::AdmissionUnavailable => AdmissionUnavailable.fmt(f),
            Self::Connection(error) => error.fmt(f),
            Self::Provider(error) => error.fmt(f),
            Self::History { stage, error } => {
                write!(f, "could not confirm saving {stage}: {error}")
            }
            Self::ProviderAndHistory {
                provider_error,
                stage,
                error,
            } => write!(
                f,
                "{provider_error}; could not confirm saving {stage}: {error}"
            ),
        }
    }
}

impl From<ConnectionError> for RecordedTurnError {
    fn from(error: ConnectionError) -> Self {
        Self::Connection(error)
    }
}

impl std::error::Error for RecordedTurnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Admission(error) => Some(error),
            Self::AdmissionUnavailable => None,
            Self::Connection(error) => Some(error),
            Self::Provider(error) => Some(error),
            Self::History { error, .. } | Self::ProviderAndHistory { error, .. } => Some(error),
        }
    }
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

/// A provider failure or a rejected message from the caller's recorder.
#[derive(Debug)]
pub enum TurnError<E> {
    /// The provider failed or requested an unavailable tool.
    Provider(ProviderError),
    /// The caller could not acknowledge a message.
    Record(E),
}

impl<E> From<ProviderError> for TurnError<E> {
    fn from(error: ProviderError) -> Self {
        Self::Provider(error)
    }
}

impl<E: fmt::Display> fmt::Display for TurnError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Provider(error) => error.fmt(f),
            Self::Record(error) => write!(f, "could not record message: {error}"),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for TurnError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Provider(error) => Some(error),
            Self::Record(error) => Some(error),
        }
    }
}
