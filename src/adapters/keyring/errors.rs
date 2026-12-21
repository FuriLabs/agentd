use std::{error::Error, fmt};

use secret_service::Error as SecretServiceError;

/// A failure to identify, read, or write a provider credential.
#[derive(Debug)]
pub enum KeyringError {
    InvalidCredential,
    Unavailable(SecretServiceError),
    Locked,
    Missing,
    AlreadyStored,
    WrongKey,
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
            Self::InvalidCredential => "the API credential must be non-blank UTF-8 text",
            Self::Unavailable(_) => "Linux Secret Service is unavailable",
            Self::Locked => {
                "the API credential or its collection is locked; unlock the Linux keyring first"
            }
            Self::Missing => "no API credential was found for the selected connection",
            Self::AlreadyStored => "a credential already exists for this connection",
            Self::WrongKey => "the current key does not match the saved account",
            Self::Ambiguous => "multiple API credentials match the selected connection",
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

impl From<KeyringError> for crate::engine::ports::provider::ConnectionError {
    fn from(error: KeyringError) -> Self {
        Self::Credential(Box::new(error))
    }
}
