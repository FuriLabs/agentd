use std::{fmt, io};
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

#[derive(Debug)]
pub(super) enum AgentError {
    InvalidCredential,
    Connection(ConnectionError),
    InvalidDirectory,
    InvalidWorkspace(io::Error),
    NotOwner,
    Busy,
    Storage(StorageError),
    Conversation(ConversationError),
    InvalidInput,
    InvalidContext,
    MissingCaller,
    RunId(TracedError),
    Worker(TracedError),
    SessionState(TracedError),
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCredential => {
                f.write_str("expected a sealed descriptor containing a nonempty API key")
            }
            Self::Connection(error) => error.fmt(f),
            Self::InvalidWorkspace(_) => f.write_str("expected a workspace directory descriptor"),
            Self::InvalidDirectory => {
                f.write_str("provide at most one storage directory descriptor")
            }
            Self::NotOwner => f.write_str("session not open on this connection"),
            Self::Busy => f.write_str("session busy or session limit reached"),
            Self::Storage(error) => error.fmt(f),
            Self::Conversation(error) => error.fmt(f),
            Self::InvalidInput => f.write_str("invalid model or prompt"),
            Self::InvalidContext => f.write_str("invalid context scope, label or text"),
            Self::MissingCaller => f.write_str("missing caller"),
            Self::RunId(_) => f.write_str("cannot generate run ID"),
            Self::Worker(_) => f.write_str("agent worker stopped"),
            Self::SessionState(_) => f.write_str("could not access session state"),
        }
    }
}

impl std::error::Error for AgentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Connection(error) => Some(error),
            Self::RunId(error) | Self::Worker(error) | Self::SessionState(error) => Some(error),
            Self::InvalidWorkspace(error) => Some(error),
            Self::Storage(error) => Some(error),
            Self::Conversation(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ConnectionError> for AgentError {
    fn from(error: ConnectionError) -> Self {
        Self::Connection(error)
    }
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
