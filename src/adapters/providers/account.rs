use super::chat_client::{ChatClient, PingInfo};
use super::{ProviderProtocol, openai_compatible::OpenAiCompatibleProvider};
use crate::adapters::keyring::{Keyring, KeyringError};
use crate::configs::provider;
use crate::engine::ports::provider::{ConnectionError, Provider};

/// Validated account identity. The key stays in Secret Service between requests.
pub(crate) struct ProviderAccount {
    protocol: ProviderProtocol,
    endpoint: reqwest::Url,
    profile: String,
}

impl ProviderAccount {
    pub(crate) fn new(endpoint: &str, profile: &str) -> Result<Self, ConnectionError> {
        if endpoint.len() > provider::MAX_ENDPOINT_BYTES
            || endpoint.trim() != endpoint
            || endpoint.chars().any(char::is_control)
        {
            return Err(ConnectionError::InvalidEndpoint);
        }
        let endpoint = OpenAiCompatibleProvider::parse_endpoint(endpoint)
            .map_err(|_| ConnectionError::InvalidEndpoint)?;
        if endpoint.as_str().len() > provider::MAX_ENDPOINT_BYTES {
            return Err(ConnectionError::InvalidEndpoint);
        }
        if profile.is_empty()
            || profile.len() > provider::MAX_PROFILE_BYTES
            || profile.trim() != profile
            || profile.chars().any(char::is_control)
        {
            return Err(ConnectionError::InvalidProfile);
        }
        Ok(Self {
            protocol: ProviderProtocol::OpenAiCompatible,
            endpoint,
            profile: profile.into(),
        })
    }

    pub(crate) fn protocol(&self) -> ProviderProtocol {
        self.protocol
    }

    pub(crate) fn endpoint(&self) -> &str {
        self.endpoint.as_str()
    }

    pub(crate) fn profile(&self) -> &str {
        &self.profile
    }

    /// Probe only an enrolled destination.
    pub(crate) fn ping(&self) -> Result<PingInfo, ConnectionError> {
        if !Keyring::connect()?.contains(self)? {
            return Err(KeyringError::Missing.into());
        }
        Ok(ChatClient::try_new()?.ping(self.endpoint())?)
    }

    /// Open credentials only after run admission.
    pub(crate) fn connect(&self, model: &str) -> Result<Box<dyn Provider>, ConnectionError> {
        let token = Keyring::connect()?.load(self)?;
        Ok(Box::new(OpenAiCompatibleProvider::build(
            self.endpoint.clone(),
            model.to_owned(),
            Some(token),
        )?))
    }
}
