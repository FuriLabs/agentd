use secret_service::Error as SecretServiceError;

/// A failure to identify, read, or write a provider credential.
#[derive(Debug, thiserror::Error)]
pub enum KeyringError {
    #[error("the API credential must be non-blank UTF-8 text")]
    InvalidCredential,
    #[error("Linux Secret Service is unavailable")]
    Unavailable(#[source] SecretServiceError),
    #[error("the API credential or its collection is locked; unlock the Linux keyring first")]
    Locked,
    #[error("no API credential was found for the selected connection")]
    Missing,
    #[error("a credential already exists for this connection")]
    AlreadyStored,
    #[error("the current key does not match the saved account")]
    WrongKey,
    #[error("multiple API credentials match the selected connection")]
    Ambiguous,
    #[error("Linux Secret Service has no default keyring collection")]
    NoDefaultCollection,
    #[error("Linux Secret Service could not complete the credential operation")]
    Service(#[source] SecretServiceError),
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

impl From<KeyringError> for crate::engine::ports::provider::ConnectionError {
    fn from(error: KeyringError) -> Self {
        Self::Credential(Box::new(error))
    }
}
