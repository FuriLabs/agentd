use std::io;
use tokio::task::JoinError;
use zbus::fdo;

use crate::adapters::keyring::KeyringError;
use crate::adapters::logging::{ErrorReport, TracedError};
use crate::adapters::storage::StorageError;
use crate::core::runs::InvalidSessionId;
use crate::engine::conversation::ConversationError;
use crate::engine::ports::provider::ConnectionError;

impl From<InvalidSessionId> for fdo::Error {
    fn from(error: InvalidSessionId) -> Self {
        Self::InvalidArgs(error.to_string())
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum AgentError {
    #[error("expected a sealed descriptor containing a nonempty API key")]
    InvalidCredential,
    #[error("{0}")]
    Connection(#[from] ConnectionError),
    #[error("provide at most one storage directory descriptor")]
    InvalidDirectory,
    #[error("expected a workspace directory descriptor")]
    InvalidWorkspace(#[source] io::Error),
    #[error("session not open on this connection")]
    NotOwner,
    #[error("session busy or session limit reached")]
    Busy,
    #[error("{0}")]
    Storage(#[source] StorageError),
    #[error("{0}")]
    Conversation(#[source] ConversationError),
    #[error("invalid model or prompt")]
    InvalidInput,
    #[error("invalid context scope, label or text")]
    InvalidContext,
    #[error("missing caller")]
    MissingCaller,
    #[error("cannot generate run ID")]
    RunId(#[source] TracedError),
    #[error("agent worker stopped")]
    Worker(#[source] TracedError),
    #[error("could not access session state")]
    SessionState(#[source] TracedError),
}

impl From<KeyringError> for AgentError {
    fn from(error: KeyringError) -> Self {
        Self::Connection(error.into())
    }
}

impl From<JoinError> for AgentError {
    fn from(error: JoinError) -> Self {
        Self::Worker(TracedError::capture(error))
    }
}

impl<T> From<std::sync::PoisonError<T>> for AgentError {
    fn from(_: std::sync::PoisonError<T>) -> Self {
        // Do not retain the lock or its protected state in an error.
        Self::SessionState(TracedError::capture(std::sync::PoisonError::new(())))
    }
}

impl From<AgentError> for fdo::Error {
    fn from(error: AgentError) -> Self {
        let message = error.to_string();
        ErrorReport::log("Agentd", &message, &error);
        match error {
            AgentError::InvalidCredential
            | AgentError::Storage(StorageError::InvalidSnapshot)
            | AgentError::InvalidWorkspace(_)
            | AgentError::InvalidDirectory
            | AgentError::InvalidInput
            | AgentError::InvalidContext => Self::InvalidArgs(message),
            AgentError::MissingCaller | AgentError::NotOwner => Self::AccessDenied(message),
            AgentError::Conversation(ConversationError::SharingRequired) => {
                Self::InteractiveAuthorizationRequired(message)
            }
            AgentError::Busy
            | AgentError::Connection(_)
            | AgentError::Storage(_)
            | AgentError::Conversation(_)
            | AgentError::RunId(_)
            | AgentError::Worker(_)
            | AgentError::SessionState(_) => Self::Failed(message),
        }
    }
}
