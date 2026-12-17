use std::fmt;

/// The history entry the workflow was trying to save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryStage {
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

/// Why a required history append was not acknowledged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryWriteError {
    /// The history writer is unavailable.
    Unavailable,
    /// The entry belongs to the wrong session.
    SessionMismatch,
    /// The entry exceeds the record size limit.
    RecordTooLong,
    /// The history writer cannot record this kind of entry.
    UnsupportedEntry,
    /// Some or all of the record may have been written without a durable acknowledgement.
    DurabilityUnknown,
}

impl fmt::Display for HistoryWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "history is unavailable",
            Self::SessionMismatch => "the record belongs to a different session",
            Self::RecordTooLong => "the record exceeds the history size limit",
            Self::UnsupportedEntry => "history cannot store this type of entry",
            Self::DurabilityUnknown => "the write may be incomplete",
        })
    }
}

/// A provider could not produce a usable reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderError {
    /// The provider endpoint, model, or credential is invalid.
    InvalidConfiguration,
    /// The provider could not complete the request.
    Unavailable,
    /// The provider refused the request.
    Rejected,
    /// The provider adapter cannot send this input.
    UnsupportedInput,
    /// The provider returned a reply the adapter could not decode.
    InvalidReply,
    /// The reply requested a tool that the turn cannot run.
    UnexpectedToolRequest,
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidConfiguration => "the endpoint, model or credential is invalid",
            Self::Unavailable => "the provider could not complete the request",
            Self::Rejected => "the provider rejected the request",
            Self::UnsupportedInput => "the provider does not support this message content",
            Self::InvalidReply => "the provider returned an invalid reply",
            Self::UnexpectedToolRequest => "the provider requested an unexpected tool call",
        })
    }
}

impl std::error::Error for ProviderError {}

/// A provider failure or a rejected message from the caller's recorder.
#[derive(Debug)]
pub enum TurnError<E> {
    /// The provider failed or requested an unavailable tool.
    Provider(ProviderError),
    /// The caller could not acknowledge a message.
    Record(E),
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
