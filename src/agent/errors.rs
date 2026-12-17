//! Failures from the turn workflows.

use super::session::MAX_CONTEXT_BYTES;
use crate::errors::HistoryStage;
use crate::history::HistoryWriteError;
use crate::provider::ProviderError;
use crate::runs::{AdmissionError, RunOutcome};
use std::fmt;

/// The stage at which a session failed.
#[derive(Debug)]
pub enum SessionFailure<OpenError, ConnectError> {
    OpenHistory(OpenError),
    Connect(ConnectError),
    Chat(SessionError),
}

impl<O, C> From<SessionError> for SessionFailure<O, C> {
    fn from(error: SessionError) -> Self {
        Self::Chat(error)
    }
}

/// A session that could not send context or produce a saved reply.
#[derive(Debug, PartialEq, Eq)]
pub enum SessionError {
    /// No prompt was supplied.
    EmptyPrompt,
    /// Sharing the saved exchange needs user approval.
    SharingRequired,
    /// The latest completed exchange cannot be sent by the text workflow.
    UnsupportedHistory,
    /// The selected text and current prompt exceed the context limit.
    ContextTooLarge,
    /// The workflow failed during the turn.
    Turn(RecordedTurnError),
    /// The run ended without completing.
    Interrupted(RunOutcome),
    /// No assistant reply was recorded by a completed turn.
    MissingReply,
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPrompt => f.write_str("the prompt must not be empty"),
            Self::SharingRequired => f.write_str("sending the previous exchange requires approval"),
            Self::UnsupportedHistory => {
                f.write_str("the latest completed exchange is not a text exchange")
            }
            Self::ContextTooLarge => write!(
                f,
                "the prompt and selected history exceed {} KiB",
                MAX_CONTEXT_BYTES / 1024
            ),
            Self::Turn(error) => write!(f, "session failed: {error}"),
            Self::Interrupted(RunOutcome::Cancelled) => f.write_str("session was cancelled"),
            Self::Interrupted(RunOutcome::Completed) | Self::MissingReply => {
                f.write_str("completed session has no saved reply")
            }
        }
    }
}

impl fmt::Display for RecordedTurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Admission(error) => error.fmt(f),
            Self::AdmissionUnavailable => f.write_str("could not check for active runs"),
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

/// A text turn that could not complete or save its required history.
#[derive(Debug, PartialEq, Eq)]
pub enum RecordedTurnError {
    /// The run was rejected before starting.
    Admission(AdmissionError),
    /// The run coordinator could not access its admission state.
    AdmissionUnavailable,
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
