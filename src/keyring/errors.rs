use std::{error::Error, fmt};

use secret_service::Error as SecretServiceError;

/// A failure to identify, read, or write a Studio credential.
#[derive(Debug)]
pub enum KeyringError {
    InvalidEndpoint,
    InvalidProfile,
    InvalidCredential,
    Unavailable(SecretServiceError),
    Locked,
    Missing,
    Ambiguous,
    NoDefaultCollection,
    Service(SecretServiceError),
}

impl KeyringError {
    pub(super) fn from_default_collection(error: SecretServiceError) -> Self {
        match error {
            SecretServiceError::NoResult => Self::NoDefaultCollection,
            _ => error.into(),
        }
    }
}

impl From<SecretServiceError> for KeyringError {
    fn from(error: SecretServiceError) -> Self {
        match error {
            SecretServiceError::Locked => Self::Locked,
            SecretServiceError::Unavailable => Self::Unavailable(error),
            _ => Self::Service(error),
        }
    }
}

impl fmt::Display for KeyringError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidEndpoint => "the credential endpoint must be an HTTP(S) URL without user info, a query, or a fragment",
            Self::InvalidProfile => "the credential profile ID is invalid",
            Self::InvalidCredential => "the API credential must be non-blank UTF-8 text",
            Self::Unavailable(_) => "Linux Secret Service is unavailable",
            Self::Locked => "the API credential or its collection is locked; unlock the Linux keyring first",
            Self::Missing => "no Studio API credential was found for the selected connection",
            Self::Ambiguous => "multiple Studio API credentials match the selected connection",
            Self::NoDefaultCollection => "Linux Secret Service has no default keyring collection",
            Self::Service(_) => "Linux Secret Service could not complete the credential operation",
        })
    }
}

impl Error for KeyringError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Unavailable(error) | Self::Service(error) => Some(error),
            _ => None,
        }
    }
}
