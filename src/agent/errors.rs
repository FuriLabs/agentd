//! Failures from the turn workflows.

use crate::errors::HistoryStage;
use crate::history::HistoryWriteError;
use crate::provider::ProviderError;
use crate::runs::AdmissionError;
use std::fmt;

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
